//! `ls`: list directory contents with columns, colours and natural sort.

use alloc::collections::BTreeSet;
use alloc::vec;
use core::cmp::Ordering;

use fe_ulib::abi::fs::FileType;
use fe_ulib::fs::{self, Metadata};
use fe_ulib::io::stdout;
use fe_ulib::prelude::*;
use fe_ulib::{env, term};
use fe_util::args::Command;
use fe_util::text::sort::natural_cmp;
use fe_util::text::width::str_width;
use fe_util::tz::TimeZone;

use crate::util::owner::Names;
use crate::util::{
    human, join, list_dir, local, mode_string, now_nanos, options, put, quote, time_zone, usage,
    warn,
};

const SIX_MONTHS_NS: i64 = 182 * 86_400 * 1_000_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    One,
    Long,
    Columns,
    Across,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortBy {
    Name,
    Time,
    Size,
    None,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Indicator {
    None,
    Slash,
    Classify,
}

struct LsOpts {
    all: bool,
    almost_all: bool,
    human: bool,
    recursive: bool,
    reverse: bool,
    directory: bool,
    inode: bool,
    blocks: bool,
    dereference: bool,
    numeric: bool,
    no_owner: bool,
    no_group: bool,
    color: bool,
    width: usize,
    format: Format,
    sort: SortBy,
    indicator: Indicator,
}

struct Entry {
    name: String,
    path: String,
    meta: Option<Metadata>,
    link_target: Option<String>,
    broken_link: bool,
}

fn is_archive_name(name: &str) -> bool {
    for ext in [
        ".tar", ".gz", ".tgz", ".bz2", ".xz", ".zst", ".zip", ".7z", ".rar", ".deb", ".rpm",
    ] {
        if name.ends_with(ext) {
            return true;
        }
    }
    false
}

fn color_code(entry: &Entry) -> Option<&'static str> {
    let meta = entry.meta?;
    let mode = meta.mode();
    match meta.file_type().kind() {
        FileType::Dir => Some("\x1b[01;34m"),
        FileType::Symlink => {
            if entry.broken_link {
                Some("\x1b[01;31m")
            } else {
                Some("\x1b[01;36m")
            }
        }
        FileType::Pipe => Some("\x1b[33m"),
        FileType::Socket => Some("\x1b[01;35m"),
        FileType::BlockDev | FileType::CharDev => Some("\x1b[01;33m"),
        FileType::File => {
            if mode & 0o4000 != 0 {
                Some("\x1b[37;41m")
            } else if mode & 0o2000 != 0 {
                Some("\x1b[30;43m")
            } else if mode & 0o111 != 0 {
                Some("\x1b[01;32m")
            } else if is_archive_name(&entry.name) {
                Some("\x1b[01;31m")
            } else {
                None
            }
        }
    }
}

fn indicator_char(entry: &Entry, ind: Indicator, long_mode: bool) -> Option<char> {
    let meta = entry.meta?;
    match ind {
        Indicator::None => None,
        Indicator::Slash => meta.is_dir().then_some('/'),
        Indicator::Classify => match meta.file_type().kind() {
            FileType::Dir => Some('/'),
            FileType::Symlink => (!long_mode).then_some('@'),
            FileType::Pipe => Some('|'),
            FileType::Socket => Some('='),
            FileType::File if meta.mode() & 0o111 != 0 => Some('*'),
            _ => None,
        },
    }
}

fn display_prefix(entry: &Entry, opts: &LsOpts, ino_w: usize, blk_w: usize) -> String {
    let mut out = String::new();
    if opts.inode {
        let ino = entry.meta.map_or(0, |m| m.ino());
        if ino_w > 0 {
            out.push_str(&format!("{ino:>ino_w$} "));
        } else {
            out.push_str(&format!("{ino} "));
        }
    }
    if opts.blocks {
        let kb = entry.meta.map_or(0, |m| m.allocated().div_ceil(1024));
        let txt = if opts.human {
            human(kb * 1024)
        } else {
            kb.to_string()
        };
        if blk_w > 0 {
            out.push_str(&format!("{txt:>blk_w$} "));
        } else {
            out.push_str(&format!("{txt} "));
        }
    }
    out
}

fn escape_control_chars(s: &str) -> String {
    if !s.chars().any(char::is_control) {
        return String::from(s);
    }
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let code = c as u32;
                if code <= 0xff {
                    out.push_str(&format!("\\x{code:02x}"));
                } else {
                    out.push_str(&format!("\\u{{{code:04x}}}"));
                }
            }
            c => out.push(c),
        }
    }
    out
}

fn format_name(entry: &Entry, opts: &LsOpts, long_mode: bool) -> (String, usize) {
    let escaped = escape_control_chars(&entry.name);
    let mut plain_w = str_width(&escaped);
    let mut out = String::new();
    if opts.color
        && let Some(code) = color_code(entry)
    {
        out.push_str(code);
        out.push_str(&escaped);
        out.push_str("\x1b[0m");
    } else {
        out.push_str(&escaped);
    }
    if let Some(ch) = indicator_char(entry, opts.indicator, long_mode) {
        out.push(ch);
        plain_w += 1;
    }
    (out, plain_w)
}

fn stat_entry(name: String, full_path: String, deref: bool, need_meta: bool) -> Entry {
    if !need_meta {
        return Entry {
            name,
            path: full_path,
            meta: None,
            link_target: None,
            broken_link: false,
        };
    }
    let meta = if deref {
        fs::metadata(&full_path).or_else(|_| fs::symlink_metadata(&full_path))
    } else {
        fs::symlink_metadata(&full_path)
    }
    .ok();

    let (link_target, broken_link) = if let Some(m) = meta
        && m.is_symlink()
    {
        let target = fs::read_link(&full_path).ok();
        let broken = fs::metadata(&full_path).is_err();
        (target, broken)
    } else {
        (None, false)
    };

    Entry {
        name,
        path: full_path,
        meta,
        link_target,
        broken_link,
    }
}

fn sort_entries(entries: &mut [Entry], opts: &LsOpts) {
    if opts.sort == SortBy::None {
        return;
    }
    entries.sort_by(|a, b| {
        let ord = match opts.sort {
            SortBy::Name => natural_cmp(&a.name, &b.name),
            SortBy::Time => {
                let ta = a.meta.map_or(0, |m| m.stat().mtime);
                let tb = b.meta.map_or(0, |m| m.stat().mtime);
                tb.cmp(&ta).then_with(|| natural_cmp(&a.name, &b.name))
            }
            SortBy::Size => {
                let sa = a.meta.map_or(0, |m| m.len());
                let sb = b.meta.map_or(0, |m| m.len());
                sb.cmp(&sa).then_with(|| natural_cmp(&a.name, &b.name))
            }
            SortBy::None => Ordering::Equal,
        };
        if opts.reverse { ord.reverse() } else { ord }
    });
}

fn format_date(zone: &TimeZone, now: i64, mtime: i64) -> String {
    let z = local(zone, mtime);
    let diff = now.saturating_sub(mtime).abs();
    if diff < SIX_MONTHS_NS {
        z.format("%b %e %H:%M")
    } else {
        z.format("%b %e  %Y")
    }
}

fn print_long(entries: &[Entry], opts: &LsOpts, names: &Names, zone: &TimeZone, show_total: bool) {
    if show_total {
        let total_kb: u64 = entries
            .iter()
            .filter_map(|e| e.meta)
            .map(|m| m.allocated().div_ceil(1024))
            .sum();
        let total_str = if opts.human {
            human(total_kb * 1024)
        } else {
            total_kb.to_string()
        };
        let line = format!("total {total_str}\n");
        put(line.as_bytes());
    }

    if entries.is_empty() {
        return;
    }

    let now = now_nanos();
    struct Row {
        ino: String,
        blk: String,
        mode: String,
        nlink: String,
        owner: String,
        group: String,
        size: String,
        date: String,
        name: String,
    }

    let mut rows = Vec::with_capacity(entries.len());
    let (mut w_ino, mut w_blk, mut w_nlink, mut w_owner, mut w_group, mut w_size) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);

    for e in entries {
        let (ino, blk, mode, nlink, owner, group, size, date) = match e.meta {
            Some(m) => {
                let ino = if opts.inode {
                    m.ino().to_string()
                } else {
                    String::new()
                };
                let blk = if opts.blocks {
                    let kb = m.allocated().div_ceil(1024);
                    if opts.human {
                        human(kb * 1024)
                    } else {
                        kb.to_string()
                    }
                } else {
                    String::new()
                };
                let mode = mode_string(m.file_type().kind(), m.mode());
                let nlink = m.nlink().to_string();
                let owner = if opts.no_owner {
                    String::new()
                } else if opts.numeric {
                    m.uid().to_string()
                } else {
                    names.user(m.uid())
                };
                let group = if opts.no_group {
                    String::new()
                } else if opts.numeric {
                    m.gid().to_string()
                } else {
                    names.group(m.gid())
                };
                let size = if opts.human {
                    human(m.len())
                } else {
                    m.len().to_string()
                };
                let date = format_date(zone, now, m.stat().mtime);
                (ino, blk, mode, nlink, owner, group, size, date)
            }
            None => (
                String::from("?"),
                String::from("?"),
                String::from("??????????"),
                String::from("?"),
                String::from("?"),
                String::from("?"),
                String::from("?"),
                String::from("            "),
            ),
        };
        w_ino = w_ino.max(ino.len());
        w_blk = w_blk.max(blk.len());
        w_nlink = w_nlink.max(nlink.len());
        w_owner = w_owner.max(owner.len());
        w_group = w_group.max(group.len());
        w_size = w_size.max(size.len());

        let (mut shown_name, _) = format_name(e, opts, true);
        if let Some(ref target) = e.link_target {
            shown_name.push_str(" -> ");
            shown_name.push_str(&escape_control_chars(target));
        }
        rows.push(Row {
            ino,
            blk,
            mode,
            nlink,
            owner,
            group,
            size,
            date,
            name: shown_name,
        });
    }

    let mut line = String::new();
    for r in rows {
        line.clear();
        if opts.inode {
            line.push_str(&format!("{:>w_ino$} ", r.ino));
        }
        if opts.blocks {
            line.push_str(&format!("{:>w_blk$} ", r.blk));
        }
        line.push_str(&format!("{} {:>w_nlink$}", r.mode, r.nlink));
        if !opts.no_owner {
            line.push_str(&format!(" {:<w_owner$}", r.owner));
        }
        if !opts.no_group {
            line.push_str(&format!(" {:<w_group$}", r.group));
        }
        line.push_str(&format!(" {:>w_size$} {} {}\n", r.size, r.date, r.name));
        put(line.as_bytes());
    }
}

/// Choose the greatest number of columns that fit inside `max_width` when items
/// flow down each column (`-C`) or across rows (`-x`).
fn compute_column_widths(widths: &[usize], max_width: usize, across: bool) -> (usize, Vec<usize>) {
    let n = widths.len();
    if n == 0 {
        return (1, Vec::new());
    }
    let gap = 2usize;
    let max_cols = n.min(max_width.saturating_add(gap) / 3).max(1);
    for ncols in (2..=max_cols).rev() {
        let nrows = n.div_ceil(ncols);
        let mut col_w = vec![0usize; ncols];
        for (idx, &w) in widths.iter().enumerate() {
            let col = if across { idx % ncols } else { idx / nrows };
            if col < ncols {
                col_w[col] = col_w[col].max(w);
            }
        }
        // Trim unused trailing columns.
        while col_w.len() > 1 && col_w.last() == Some(&0) {
            col_w.pop();
        }
        let total: usize = col_w
            .iter()
            .copied()
            .fold(0usize, usize::saturating_add)
            .saturating_add(gap.saturating_mul(col_w.len().saturating_sub(1)));
        if total <= max_width {
            return (col_w.len(), col_w);
        }
    }
    (1, vec![widths.iter().copied().max().unwrap_or(0)])
}

fn print_entries(
    entries: &[Entry],
    opts: &LsOpts,
    names: &Names,
    zone: &TimeZone,
    show_total: bool,
) {
    if opts.format == Format::Long {
        print_long(entries, opts, names, zone, show_total);
        return;
    }
    if entries.is_empty() {
        return;
    }

    let ino_w = if opts.inode {
        entries
            .iter()
            .filter_map(|e| e.meta)
            .map(|m| m.ino().to_string().len())
            .max()
            .unwrap_or(0)
    } else {
        0
    };
    let blk_w = if opts.blocks {
        entries
            .iter()
            .filter_map(|e| e.meta)
            .map(|m| {
                let kb = m.allocated().div_ceil(1024);
                if opts.human {
                    human(kb * 1024).len()
                } else {
                    kb.to_string().len()
                }
            })
            .max()
            .unwrap_or(0)
    } else {
        0
    };

    if opts.format == Format::One {
        for e in entries {
            let prefix = display_prefix(e, opts, ino_w, blk_w);
            let (name, _) = format_name(e, opts, false);
            let line = format!("{prefix}{name}\n");
            put(line.as_bytes());
        }
        return;
    }

    let mut cells: Vec<(String, usize)> = Vec::with_capacity(entries.len());
    let mut plain_widths: Vec<usize> = Vec::with_capacity(entries.len());
    for e in entries {
        let prefix = display_prefix(e, opts, ino_w, blk_w);
        let (name, name_w) = format_name(e, opts, false);
        let total_w = str_width(&prefix) + name_w;
        let mut cell = prefix;
        cell.push_str(&name);
        cells.push((cell, total_w));
        plain_widths.push(total_w);
    }

    let across = opts.format == Format::Across;
    let (ncols, col_w) = compute_column_widths(&plain_widths, opts.width, across);
    if ncols <= 1 {
        for (cell, _) in cells {
            let line = format!("{cell}\n");
            put(line.as_bytes());
        }
        return;
    }

    let n = cells.len();
    let nrows = n.div_ceil(ncols);
    let mut line = String::new();
    for r in 0..nrows {
        line.clear();
        let mut last_c = 0usize;
        for c in 0..ncols {
            let idx = if across { r * ncols + c } else { c * nrows + r };
            if idx < n {
                last_c = c;
            }
        }
        for (c, col_width) in col_w.iter().enumerate().take(last_c + 1) {
            let idx = if across { r * ncols + c } else { c * nrows + r };
            if let Some((cell, cell_w)) = cells.get(idx) {
                line.push_str(cell);
                if c < last_c {
                    let pad = col_width.saturating_sub(*cell_w) + 2;
                    for _ in 0..pad {
                        line.push(' ');
                    }
                }
            }
        }
        line.push('\n');
        put(line.as_bytes());
    }
}

#[allow(clippy::too_many_arguments)]
fn list_directory(
    dir_path: &str,
    opts: &LsOpts,
    names: &Names,
    zone: &TimeZone,
    show_header: bool,
    printed_any: &mut bool,
    visited: &mut BTreeSet<(u32, u64)>,
    exit_code: &mut i32,
) {
    let mut read_err = false;
    let raw_names = match list_dir("ls", dir_path, &mut read_err) {
        Ok(list) => list,
        Err(e) => {
            warn!("ls", "cannot open directory {}: {e}", quote(dir_path));
            *exit_code = (*exit_code).max(2);
            return;
        }
    };
    if read_err {
        *exit_code = (*exit_code).max(1);
    }

    if *printed_any {
        put(b"\n");
    }
    if show_header {
        let hdr = format!("{}:\n", escape_control_chars(dir_path));
        put(hdr.as_bytes());
    }
    *printed_any = true;

    let need_meta = opts.format == Format::Long
        || opts.sort == SortBy::Time
        || opts.sort == SortBy::Size
        || opts.inode
        || opts.blocks
        || opts.color
        || opts.indicator != Indicator::None
        || opts.recursive;

    let mut entries = Vec::new();
    if opts.all {
        entries.push(stat_entry(
            String::from("."),
            String::from(dir_path),
            opts.dereference,
            need_meta,
        ));
        entries.push(stat_entry(
            String::from(".."),
            join(dir_path, ".."),
            opts.dereference,
            need_meta,
        ));
    }
    for name in raw_names {
        if !opts.all && !opts.almost_all && name.starts_with('.') {
            continue;
        }
        let full = join(dir_path, &name);
        entries.push(stat_entry(name, full, opts.dereference, need_meta));
    }

    sort_entries(&mut entries, opts);
    print_entries(&entries, opts, names, zone, true);

    if opts.recursive {
        for e in &entries {
            if e.name == "." || e.name == ".." {
                continue;
            }
            if let Some(m) = e.meta
                && m.is_dir()
            {
                let key = (m.dev(), m.ino());
                if visited.insert(key) {
                    list_directory(
                        &e.path,
                        opts,
                        names,
                        zone,
                        true,
                        printed_any,
                        visited,
                        exit_code,
                    );
                    visited.remove(&key);
                } else {
                    warn!(
                        "ls",
                        "{}: not listing already-listed directory",
                        quote(&e.path)
                    );
                    *exit_code = (*exit_code).max(2);
                }
            }
        }
    }
}

/// The `ls` command.
pub fn ls(args: &[String]) -> i32 {
    let command = Command::new("ls")
        .about("List directory contents.")
        .flag('a', "all", "Do not ignore entries starting with .")
        .flag('A', "almost-all", "Do not list implied . and ..")
        .flag('l', "", "Use a long listing format")
        .flag('h', "human-readable", "Print human readable sizes")
        .flag('R', "recursive", "List subdirectories recursively")
        .flag('t', "", "Sort by modification time, newest first")
        .flag('S', "", "Sort by file size, largest first")
        .flag('r', "reverse", "Reverse order while sorting")
        .flag('1', "", "List one file per line")
        .flag('C', "", "List entries by columns")
        .flag('x', "", "List entries by lines instead of by columns")
        .flag(
            'd',
            "directory",
            "List directories themselves, not their contents",
        )
        .flag('i', "inode", "Print the index number of each file")
        .flag(
            's',
            "size",
            "Print the allocated size of each file, in blocks",
        )
        .flag(
            'F',
            "classify",
            "Append indicator (one of */=@|) to entries",
        )
        .flag('p', "", "Append / indicator to directories")
        .flag('L', "dereference", "Show information for symlink target")
        .flag(
            'n',
            "numeric-uid-gid",
            "Like -l, but list numeric user and group IDs",
        )
        .flag('g', "", "Like -l, but do not list owner")
        .flag('o', "", "Like -l, but do not list group information")
        .flag('U', "", "Do not sort, list entries in directory order")
        .flag('f', "", "Do not sort, enable -aU")
        .flag('v', "", "Natural sort of version numbers within text")
        .option('w', "width", "COLS", "Set output width to COLS")
        .optional_value(
            None,
            "color",
            "WHEN",
            "Colorize the output: always, auto, never",
        )
        .positional("FILE", "Files or directories to list", 0, usize::MAX);

    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let is_tty = stdout().is_terminal();
    let width = match matches.parsed::<usize>("width") {
        Ok(Some(0)) => usize::MAX,
        Ok(Some(w)) => w,
        Ok(None) => term::size(&stdout())
            .ok()
            .map(|s| usize::from(s.cols))
            .filter(|&c| c > 0)
            .or_else(|| {
                env::var("COLUMNS")
                    .ok()
                    .and_then(|v| v.parse::<usize>().ok())
                    .filter(|&c| c > 0)
            })
            .unwrap_or(80),
        Err(e) => {
            eprintln!("{e}");
            return e.exit_code();
        }
    };

    let color = if matches.flag("color") {
        match matches.value("color").unwrap_or("always") {
            "always" | "yes" | "force" => true,
            "never" | "no" | "none" => false,
            "auto" | "tty" | "if-tty" => is_tty && env::var("NO_COLOR").is_err(),
            other => return usage("ls", format_args!("invalid --color value {}", quote(other))),
        }
    } else {
        is_tty && env::var("NO_COLOR").is_err()
    };

    let f_flag = matches.flag("f");
    let format = match matches.last_of(&["1", "l", "n", "g", "o", "C", "x"]) {
        Some("1") => Format::One,
        Some("l" | "n" | "g" | "o") => Format::Long,
        Some("C") => Format::Columns,
        Some("x") => Format::Across,
        _ => {
            if is_tty {
                Format::Columns
            } else {
                Format::One
            }
        }
    };

    let sort = if f_flag {
        SortBy::None
    } else {
        match matches.last_of(&["t", "S", "U", "v"]) {
            Some("t") => SortBy::Time,
            Some("S") => SortBy::Size,
            Some("U") => SortBy::None,
            _ => SortBy::Name,
        }
    };

    let indicator = match matches.last_of(&["F", "p"]) {
        Some("F") => Indicator::Classify,
        Some("p") => Indicator::Slash,
        _ => Indicator::None,
    };

    let opts = LsOpts {
        all: matches.flag("all") || f_flag,
        almost_all: matches.flag("almost-all"),
        human: matches.flag("human-readable"),
        recursive: matches.flag("recursive"),
        reverse: matches.flag("reverse"),
        directory: matches.flag("directory"),
        inode: matches.flag("inode"),
        blocks: matches.flag("size"),
        dereference: matches.flag("dereference"),
        numeric: matches.flag("numeric-uid-gid"),
        no_owner: matches.flag("g"),
        no_group: matches.flag("o"),
        color,
        width,
        format,
        sort,
        indicator,
    };

    let names = Names::load();
    let zone = time_zone();
    let targets: Vec<String> = if matches.positionals().is_empty() {
        vec![String::from(".")]
    } else {
        matches.positionals().to_vec()
    };

    let mut exit_code = 0i32;
    let mut files: Vec<Entry> = Vec::new();
    let mut dirs: Vec<Entry> = Vec::new();

    for target in &targets {
        // Follow symlinks on command-line operands unless -l/-d/-F without -L or trailing slash.
        let follow_arg = opts.dereference
            || target.ends_with('/')
            || (!opts.directory
                && opts.format != Format::Long
                && opts.indicator == Indicator::None);
        let meta = if follow_arg {
            fs::metadata(target).or_else(|_| fs::symlink_metadata(target))
        } else {
            fs::symlink_metadata(target)
        };
        match meta {
            Ok(m) => {
                let (link_target, broken_link) = if m.is_symlink() {
                    (fs::read_link(target).ok(), fs::metadata(target).is_err())
                } else {
                    (None, false)
                };
                let entry = Entry {
                    name: target.clone(),
                    path: target.clone(),
                    meta: Some(m),
                    link_target,
                    broken_link,
                };
                if m.is_dir() && !opts.directory {
                    dirs.push(entry);
                } else {
                    files.push(entry);
                }
            }
            Err(e) => {
                warn!("ls", "cannot access {}: {e}", quote(target));
                exit_code = 2;
            }
        }
    }

    sort_entries(&mut files, &opts);
    sort_entries(&mut dirs, &opts);

    let mut printed_any = false;
    if !files.is_empty() {
        print_entries(&files, &opts, &names, &zone, false);
        printed_any = true;
    }

    let show_headers = targets.len() > 1 || opts.recursive;
    let mut visited = BTreeSet::new();
    for d in &dirs {
        if let Some(m) = d.meta {
            visited.insert((m.dev(), m.ino()));
        }
        list_directory(
            &d.path,
            &opts,
            &names,
            &zone,
            show_headers,
            &mut printed_any,
            &mut visited,
            &mut exit_code,
        );
        if let Some(m) = d.meta {
            visited.remove(&(m.dev(), m.ino()));
        }
    }

    exit_code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_layout_packs_within_width() {
        let widths = [5, 5, 5, 5, 5, 5];
        let (ncols, col_w) = compute_column_widths(&widths, 25, false);
        assert_eq!(ncols, 3);
        assert_eq!(col_w, vec![5, 5, 5]);
        let (ncols_narrow, _) = compute_column_widths(&widths, 10, false);
        assert_eq!(ncols_narrow, 1);
    }

    #[test]
    fn column_layout_handles_unlimited_width_without_overflow() {
        let widths = [3, 4, 5, 6];
        let (ncols, col_w) = compute_column_widths(&widths, usize::MAX, false);
        assert_eq!(ncols, 4);
        assert_eq!(col_w, vec![3, 4, 5, 6]);
    }

    #[test]
    fn natural_order_sorts_numbers_before_lexicographic() {
        let mut items = vec![
            Entry {
                name: "file10".into(),
                path: "file10".into(),
                meta: None,
                link_target: None,
                broken_link: false,
            },
            Entry {
                name: "file2".into(),
                path: "file2".into(),
                meta: None,
                link_target: None,
                broken_link: false,
            },
            Entry {
                name: "file1".into(),
                path: "file1".into(),
                meta: None,
                link_target: None,
                broken_link: false,
            },
        ];
        let opts = LsOpts {
            all: false,
            almost_all: false,
            human: false,
            recursive: false,
            reverse: false,
            directory: false,
            inode: false,
            blocks: false,
            dereference: false,
            numeric: false,
            no_owner: false,
            no_group: false,
            color: false,
            width: 80,
            format: Format::One,
            sort: SortBy::Name,
            indicator: Indicator::None,
        };
        sort_entries(&mut items, &opts);
        let names: Vec<&str> = items.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["file1", "file2", "file10"]);
    }
}
