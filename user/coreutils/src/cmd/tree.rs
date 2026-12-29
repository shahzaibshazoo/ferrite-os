//! `tree`: display directory hierarchy as an indented tree.

use alloc::collections::BTreeSet;
use alloc::vec;

use fe_ulib::abi::fs::FileType;
use fe_ulib::env;
use fe_ulib::fs::{self, Metadata};
use fe_ulib::io::stdout;
use fe_ulib::prelude::*;
use fe_util::args::Command;
use fe_util::text::sort::natural_cmp;

use crate::util::fnmatch::Pattern;
use crate::util::{human, join, list_dir, mode_string, options, put, quote, usage};

struct TreeGlyphs {
    branch: &'static str,
    last: &'static str,
    vert: &'static str,
    blank: &'static str,
}

const UTF8_GLYPHS: TreeGlyphs = TreeGlyphs {
    branch: "├── ",
    last: "└── ",
    vert: "│   ",
    blank: "    ",
};

const ASCII_GLYPHS: TreeGlyphs = TreeGlyphs {
    branch: "|-- ",
    last: "`-- ",
    vert: "|   ",
    blank: "    ",
};

struct TreeOpts {
    all: bool,
    dirs_only: bool,
    max_depth: Option<usize>,
    full_path: bool,
    no_indent: bool,
    show_size: bool,
    human: bool,
    show_perms: bool,
    classify: bool,
    dirs_first: bool,
    reverse: bool,
    by_time: bool,
    color: bool,
    no_report: bool,
    include: Option<Pattern>,
    exclude: Option<Pattern>,
    glyphs: &'static TreeGlyphs,
}

struct TreeItem {
    name: String,
    path: String,
    meta: Option<Metadata>,
}

fn color_for(meta: Option<Metadata>, broken: bool) -> Option<&'static str> {
    let m = meta?;
    match m.file_type().kind() {
        FileType::Dir => Some("\x1b[01;34m"),
        FileType::Symlink => Some(if broken { "\x1b[01;31m" } else { "\x1b[01;36m" }),
        FileType::Pipe => Some("\x1b[33m"),
        FileType::Socket => Some("\x1b[01;35m"),
        FileType::BlockDev | FileType::CharDev => Some("\x1b[01;33m"),
        FileType::File if m.mode() & 0o111 != 0 => Some("\x1b[01;32m"),
        FileType::File => None,
    }
}

fn classify_suffix(meta: Option<Metadata>) -> &'static str {
    let Some(m) = meta else {
        return "";
    };
    match m.file_type().kind() {
        FileType::Dir => "/",
        FileType::Symlink => "@",
        FileType::Pipe => "|",
        FileType::Socket => "=",
        FileType::File if m.mode() & 0o111 != 0 => "*",
        _ => "",
    }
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

fn format_entry_text(label: &str, path: &str, meta: Option<Metadata>, opts: &TreeOpts) -> String {
    let mut out = String::new();
    let mut bracket_parts = Vec::new();
    if opts.show_perms {
        let perms = match meta {
            Some(m) => mode_string(m.file_type().kind(), m.mode()),
            None => String::from("??????????"),
        };
        bracket_parts.push(perms);
    }
    if opts.show_size || opts.human {
        let sz = match meta {
            Some(m) if opts.human => format!("{:>5}", human(m.len())),
            Some(m) => format!("{:>10}", m.len()),
            None => String::from("?"),
        };
        bracket_parts.push(sz);
    }
    if !bracket_parts.is_empty() {
        out.push('[');
        out.push_str(&bracket_parts.join(" "));
        out.push_str("]  ");
    }

    let escaped_label = escape_control_chars(label);
    let broken = meta.is_some_and(|m| m.is_symlink()) && fs::metadata(path).is_err();
    if opts.color
        && let Some(code) = color_for(meta, broken)
    {
        out.push_str(code);
        out.push_str(&escaped_label);
        out.push_str("\x1b[0m");
    } else {
        out.push_str(&escaped_label);
    }

    if opts.classify && !meta.is_some_and(|m| m.is_symlink()) {
        out.push_str(classify_suffix(meta));
    }

    if meta.is_some_and(|m| m.is_symlink())
        && let Ok(target) = fs::read_link(path)
    {
        out.push_str(" -> ");
        out.push_str(&escape_control_chars(&target));
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn walk_tree(
    dir_path: &str,
    prefix: &str,
    depth: usize,
    opts: &TreeOpts,
    visited: &mut BTreeSet<(u32, u64)>,
    dir_count: &mut usize,
    file_count: &mut usize,
    failed: &mut bool,
) {
    if let Some(max_d) = opts.max_depth
        && depth >= max_d
    {
        return;
    }

    let mut read_err = false;
    let raw = match list_dir("tree", dir_path, &mut read_err) {
        Ok(list) => list,
        Err(_) => {
            *failed = true;
            return;
        }
    };
    if read_err {
        *failed = true;
    }

    let mut items: Vec<TreeItem> = Vec::new();
    for name in raw {
        if !opts.all && name.starts_with('.') {
            continue;
        }
        if let Some(ref ex) = opts.exclude
            && ex.matches(&name)
        {
            continue;
        }
        let full = join(dir_path, &name);
        let meta = fs::symlink_metadata(&full).ok();
        let is_dir = meta.is_some_and(|m| m.is_dir());
        if opts.dirs_only && !is_dir {
            continue;
        }
        if !is_dir
            && let Some(ref inc) = opts.include
            && !inc.matches(&name)
        {
            continue;
        }
        items.push(TreeItem {
            name,
            path: full,
            meta,
        });
    }

    items.sort_by(|a, b| {
        let mut ord = core::cmp::Ordering::Equal;
        if opts.dirs_first {
            let da = a.meta.is_some_and(|m| m.is_dir());
            let db = b.meta.is_some_and(|m| m.is_dir());
            ord = db.cmp(&da);
        }
        if ord == core::cmp::Ordering::Equal {
            ord = if opts.by_time {
                let ta = a.meta.map_or(0, |m| m.stat().mtime);
                let tb = b.meta.map_or(0, |m| m.stat().mtime);
                tb.cmp(&ta).then_with(|| natural_cmp(&a.name, &b.name))
            } else {
                natural_cmp(&a.name, &b.name)
            };
        }
        if opts.reverse { ord.reverse() } else { ord }
    });

    let total = items.len();
    for (idx, item) in items.into_iter().enumerate() {
        let is_last = idx + 1 == total;
        let is_dir = item.meta.is_some_and(|m| m.is_dir());
        if is_dir {
            *dir_count += 1;
        } else {
            *file_count += 1;
        }

        let label = if opts.full_path {
            item.path.as_str()
        } else {
            item.name.as_str()
        };
        let mut entry_str = format_entry_text(label, &item.path, item.meta, opts);

        let unreadable_dir = is_dir && fs::read_dir(&item.path).is_err();
        if unreadable_dir {
            entry_str.push_str("  [error opening dir]");
            *failed = true;
        }

        let line = if opts.no_indent {
            format!("{entry_str}\n")
        } else {
            let conn = if is_last {
                opts.glyphs.last
            } else {
                opts.glyphs.branch
            };
            format!("{prefix}{conn}{entry_str}\n")
        };
        put(line.as_bytes());

        if is_dir && !unreadable_dir {
            let key = item.meta.map(|m| (m.dev(), m.ino()));
            let can_descend = match key {
                Some(k) => visited.insert(k),
                None => true,
            };
            if can_descend {
                let mut next_prefix = String::from(prefix);
                if !opts.no_indent {
                    next_prefix.push_str(if is_last {
                        opts.glyphs.blank
                    } else {
                        opts.glyphs.vert
                    });
                }
                walk_tree(
                    &item.path,
                    &next_prefix,
                    depth + 1,
                    opts,
                    visited,
                    dir_count,
                    file_count,
                    failed,
                );
                if let Some(k) = key {
                    visited.remove(&k);
                }
            }
        }
    }
}

/// The `tree` command.
pub fn tree(args: &[String]) -> i32 {
    let command = Command::new("tree")
        .about("List contents of directories in a tree-like format.")
        .flag('a', "", "All files are listed, including hidden files")
        .flag('d', "", "List directories only")
        .option('L', "", "LEVEL", "Descend only LEVEL directories deep")
        .flag('f', "", "Print the full path prefix for each file")
        .flag('i', "", "Do not print indentation lines")
        .flag('s', "", "Print the size in bytes of each file")
        .flag('h', "", "Print the size in a human readable way")
        .flag('p', "", "Print the protections for each file")
        .flag('F', "", "Append /, =, *, @ or | as per ls -F")
        .option(
            'P',
            "",
            "PATTERN",
            "List only files matching wildcard PATTERN",
        )
        .option(
            'I',
            "",
            "PATTERN",
            "Do not list files matching wildcard PATTERN",
        )
        .flag(
            None,
            "noreport",
            "Turn off file/directory count at end of listing",
        )
        .flag(None, "dirsfirst", "List directories before files")
        .flag('r', "", "Reverse the order of the sort")
        .flag('t', "", "Sort files by last modification time")
        .flag('C', "", "Turn colorization on always")
        .flag('n', "", "Turn colorization off always")
        .option(
            None,
            "charset",
            "X",
            "Use character set X (ascii or utf-8) for line drawing",
        )
        .positional("DIR", "Directories to list", 0, usize::MAX);

    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let max_depth = match matches.parsed::<usize>("L") {
        Ok(Some(0)) => return usage("tree", "invalid level, must be greater than 0"),
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            return e.exit_code();
        }
    };

    let glyphs = match matches.value("charset") {
        Some("ascii" | "ASCII") => &ASCII_GLYPHS,
        Some("utf-8" | "UTF-8" | "utf8") | None => &UTF8_GLYPHS,
        Some(other) => return usage("tree", format_args!("unsupported charset {}", quote(other))),
    };

    let is_tty = stdout().is_terminal();
    let color = match matches.last_of(&["C", "n"]) {
        Some("C") => true,
        Some("n") => false,
        _ => is_tty && env::var("NO_COLOR").is_err(),
    };

    let opts = TreeOpts {
        all: matches.flag("a"),
        dirs_only: matches.flag("d"),
        max_depth,
        full_path: matches.flag("f"),
        no_indent: matches.flag("i"),
        show_size: matches.flag("s"),
        human: matches.flag("h"),
        show_perms: matches.flag("p"),
        classify: matches.flag("F"),
        dirs_first: matches.flag("dirsfirst"),
        reverse: matches.flag("r"),
        by_time: matches.flag("t"),
        color,
        no_report: matches.flag("noreport"),
        include: matches.value("P").map(|p| Pattern::new(p, false)),
        exclude: matches.value("I").map(|p| Pattern::new(p, false)),
        glyphs,
    };

    let roots: Vec<String> = if matches.positionals().is_empty() {
        vec![String::from(".")]
    } else {
        matches.positionals().to_vec()
    };

    let mut dir_count = 0usize;
    let mut file_count = 0usize;
    let mut failed = false;
    let mut visited = BTreeSet::new();

    for root in &roots {
        match fs::metadata(root) {
            Ok(m) => {
                let header = format_entry_text(root, root, Some(m), &opts);
                if m.is_dir() {
                    if fs::read_dir(root).is_err() {
                        let line = format!("{header}  [error opening dir]\n");
                        put(line.as_bytes());
                        failed = true;
                        continue;
                    }
                    let line = format!("{header}\n");
                    put(line.as_bytes());
                    let key = (m.dev(), m.ino());
                    visited.insert(key);
                    walk_tree(
                        root,
                        "",
                        0,
                        &opts,
                        &mut visited,
                        &mut dir_count,
                        &mut file_count,
                        &mut failed,
                    );
                    visited.remove(&key);
                } else {
                    let line = format!("{header}  [error opening dir]\n");
                    put(line.as_bytes());
                    failed = true;
                }
            }
            Err(_) => {
                let line = format!("{}  [error opening dir]\n", escape_control_chars(root));
                put(line.as_bytes());
                failed = true;
            }
        }
    }

    if !opts.no_report {
        let d_word = if dir_count == 1 {
            "directory"
        } else {
            "directories"
        };
        let f_word = if file_count == 1 { "file" } else { "files" };
        let summary = if opts.dirs_only {
            format!("\n{dir_count} {d_word}\n")
        } else {
            format!("\n{dir_count} {d_word}, {file_count} {f_word}\n")
        };
        put(summary.as_bytes());
    }

    i32::from(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_glyph_sets_match_expected_width() {
        assert_eq!(ASCII_GLYPHS.branch, "|-- ");
        assert_eq!(UTF8_GLYPHS.branch.chars().count(), 4);
        assert_eq!(UTF8_GLYPHS.last.chars().count(), 4);
    }
}
