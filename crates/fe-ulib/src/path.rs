//! Paths as text. The functions answer like those of `std::path::Path` on Unix,
//! for `&str` in and out. They only look at the text, never at the disk.

use alloc::string::String;
use alloc::vec::Vec;

/// True if the path starts at the root.
pub fn is_absolute(path: &str) -> bool {
    path.starts_with('/')
}

/// `part` below `base`. An absolute `part` replaces `base`.
pub fn join(base: &str, part: &str) -> String {
    if base.is_empty() || is_absolute(part) {
        return part.into();
    }
    let mut out = String::with_capacity(base.len() + part.len() + 1);
    out.push_str(base);
    if !base.ends_with('/') {
        out.push('/');
    }
    out.push_str(part);
    out
}

/// The names of the path, without empty ones and without `.`. An absolute path
/// does not yield the root, see [`is_absolute`].
pub fn components(path: &str) -> impl DoubleEndedIterator<Item = &str> {
    path.split('/').filter(|c| !c.is_empty() && *c != ".")
}

/// The path without trailing slashes and trailing `.` names. The root stays.
fn trimmed(path: &str) -> &str {
    let mut p = path;
    loop {
        if p.len() > 1 && (p.ends_with('/') || p.ends_with("/.")) {
            p = &p[..p.len() - 1];
        } else {
            return p;
        }
    }
}

/// The path without its last name. `None` for the root and for the empty path,
/// `Some("")` for a single relative name.
pub fn parent(path: &str) -> Option<&str> {
    let p = trimmed(path);
    if p.is_empty() || p == "/" {
        return None;
    }
    match p.rfind('/') {
        None => Some(""),
        Some(0) => Some("/"),
        Some(at) => Some(trimmed(&p[..at])),
    }
}

/// The last name of the path. `None` if it ends in `..`, is the root, or is
/// empty.
pub fn file_name(path: &str) -> Option<&str> {
    let p = trimmed(path);
    let name = p.rsplit('/').next()?;
    (!name.is_empty() && name != ".." && name != ".").then_some(name)
}

/// Split a file name at its last dot. A leading dot is part of the name.
fn split_extension(name: &str) -> (&str, Option<&str>) {
    match name.rfind('.') {
        None | Some(0) => (name, None),
        Some(at) => (&name[..at], Some(&name[at + 1..])),
    }
}

/// The file name without its extension.
pub fn file_stem(path: &str) -> Option<&str> {
    file_name(path).map(|n| split_extension(n).0)
}

/// What follows the last dot of the file name.
pub fn extension(path: &str) -> Option<&str> {
    file_name(path).and_then(|n| split_extension(n).1)
}

/// Tidy the text: no doubled slashes, no `.`, and `..` removes the name before
/// it. The result of an empty path is `.`.
///
/// This works on text only. If a name before `..` is a symbolic link, the
/// result can differ from what the system would open. Use
/// [`fs::canonicalize`](crate::fs::canonicalize) when that matters.
pub fn normalize(path: &str) -> String {
    let absolute = is_absolute(path);
    let mut names: Vec<&str> = Vec::new();
    for name in components(path) {
        if name != ".." {
            names.push(name);
        } else if names.last().is_some_and(|&n| n != "..") {
            names.pop();
        } else if !absolute {
            // Above the root there is nothing, above a relative start there is.
            names.push("..");
        }
    }
    let joined = names.join("/");
    match (absolute, joined.is_empty()) {
        (true, _) => {
            let mut out = String::from("/");
            out.push_str(&joined);
            out
        }
        (false, true) => ".".into(),
        (false, false) => joined,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const SAMPLES: &[&str] = &[
        "",
        "/",
        "//",
        "a",
        "/a",
        "a/",
        "a/b",
        "/a/b/c.txt",
        "a//b",
        "a/.",
        "a/./b",
        ".",
        "..",
        "../a",
        "a/..",
        ".bashrc",
        "/etc/.hidden",
        "archive.tar.gz",
        "name.",
        "dir.d/file",
        "..a",
        "a/b//",
    ];

    #[test]
    fn answers_match_std() {
        for &p in SAMPLES {
            let std = Path::new(p);
            let text = |o: Option<&std::ffi::OsStr>| o.map(|s| s.to_str().unwrap().into());
            let own = |o: Option<&str>| o.map(String::from);
            assert_eq!(own(file_name(p)), text(std.file_name()), "file_name {p:?}");
            assert_eq!(own(file_stem(p)), text(std.file_stem()), "file_stem {p:?}");
            assert_eq!(own(extension(p)), text(std.extension()), "extension {p:?}");
            // `std` keeps doubled slashes inside the parent, compare names.
            let ours = parent(p).map(normalize);
            let theirs = std.parent().map(|s| normalize(s.to_str().unwrap()));
            assert_eq!(ours, theirs, "parent {p:?}");
        }
    }

    #[test]
    fn join_matches_std() {
        for &a in SAMPLES {
            for &b in SAMPLES {
                if b.is_empty() {
                    continue;
                }
                let expected = Path::new(a).join(b);
                assert_eq!(join(a, b), expected.to_str().unwrap(), "{a:?} + {b:?}");
            }
        }
    }

    #[test]
    fn normalize_resolves_dots() {
        for (from, to) in [
            ("", "."),
            ("./", "."),
            ("/..", "/"),
            ("/../../a", "/a"),
            ("a/../..", ".."),
            ("../../a/./b/../c", "../../a/c"),
            ("//a///b/", "/a/b"),
            ("a/..", "."),
        ] {
            assert_eq!(normalize(from), to, "{from:?}");
        }
    }
}
