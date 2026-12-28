//! The format of the three account files: one record per line, fields
//! separated by colons.
//!
//! A file is kept as its list of lines. A line that cannot be understood is not
//! a user and not a group, but it is written back exactly as it was, so that a
//! damaged line never takes the rest of the file with it.

use alloc::string::String;
use alloc::vec::Vec;
use fe_ulib::prelude::*;

/// Longer lines are treated as damaged.
const MAX_LINE: usize = 4096;

/// A user from `/etc/passwd`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct User {
    /// The login name.
    pub name: String,
    /// The user number, 0 is root.
    pub uid: u32,
    /// The number of the primary group.
    pub gid: u32,
    /// The full name, may be empty.
    pub full_name: String,
    /// The home directory.
    pub home: String,
    /// The program that is started at login, may be empty.
    pub shell: String,
}

/// A group from `/etc/group`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Group {
    /// The name.
    pub name: String,
    /// The group number.
    pub gid: u32,
    /// Users that belong to the group besides those whose primary group it is.
    pub members: Vec<String>,
}

/// A line of `/etc/shadow`.
#[derive(Clone)]
pub(crate) struct Shadow {
    pub name: String,
    pub hash: String,
    /// Day of the last change and the ageing fields, kept as they are.
    pub rest: Vec<String>,
}

pub(crate) trait Record: Sized {
    fn parse(line: &str) -> Option<Self>;
    fn format(&self) -> String;
    fn name(&self) -> &str;
}

/// A number of a user or group. The largest value means "keep" to the kernel
/// and must never name an account: a program started for it would stay root.
pub(crate) fn parse_id(text: &str) -> Option<u32> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse()
        .ok()
        .filter(|&id| id != fe_abi::process::KEEP_ID)
}

fn usable_name(name: &str) -> bool {
    // Files may hold names that would not be accepted for a new account, but
    // never ones that are unsafe in a path or a terminal.
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with(['.', '-', '+'])
        && !name
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || "/:,".contains(c))
}

impl Record for User {
    fn parse(line: &str) -> Option<User> {
        let f: Vec<&str> = line.split(':').collect();
        let [name, _, uid, gid, full_name, home, shell] = f[..] else {
            return None;
        };
        if !usable_name(name) || !home.starts_with('/') {
            return None;
        }
        Some(User {
            name: name.into(),
            uid: parse_id(uid)?,
            gid: parse_id(gid)?,
            full_name: full_name.into(),
            home: home.into(),
            shell: shell.into(),
        })
    }

    fn format(&self) -> String {
        format!(
            "{}:x:{}:{}:{}:{}:{}",
            self.name, self.uid, self.gid, self.full_name, self.home, self.shell
        )
    }

    fn name(&self) -> &str {
        &self.name
    }
}

impl Record for Group {
    fn parse(line: &str) -> Option<Group> {
        let f: Vec<&str> = line.split(':').collect();
        let [name, _, gid, members] = f[..] else {
            return None;
        };
        if !usable_name(name) {
            return None;
        }
        Some(Group {
            name: name.into(),
            gid: parse_id(gid)?,
            members: members
                .split(',')
                .filter(|m| !m.is_empty())
                .map(String::from)
                .collect(),
        })
    }

    fn format(&self) -> String {
        format!("{}:x:{}:{}", self.name, self.gid, self.members.join(","))
    }

    fn name(&self) -> &str {
        &self.name
    }
}

impl Record for Shadow {
    fn parse(line: &str) -> Option<Shadow> {
        let mut f = line.split(':');
        let name = f.next()?;
        let hash = f.next()?;
        if !usable_name(name) {
            return None;
        }
        Some(Shadow {
            name: name.into(),
            hash: hash.into(),
            rest: f.map(String::from).collect(),
        })
    }

    fn format(&self) -> String {
        let mut out = format!("{}:{}", self.name, self.hash);
        for field in &self.rest {
            out.push(':');
            out.push_str(field);
        }
        out
    }

    fn name(&self) -> &str {
        &self.name
    }
}

struct Line<R> {
    raw: Vec<u8>,
    record: Option<R>,
}

/// The lines of one account file.
pub(crate) struct Table<R> {
    lines: Vec<Line<R>>,
}

/// The bytes before the first colon, also of a damaged line.
fn first_field(raw: &[u8]) -> &[u8] {
    raw.split(|&b| b == b':').next().unwrap_or(raw)
}

impl<R: Record> Table<R> {
    pub fn parse(bytes: &[u8]) -> Table<R> {
        let mut pieces: Vec<&[u8]> = bytes.split(|&b| b == b'\n').collect();
        if pieces.last().is_some_and(|p| p.is_empty()) {
            pieces.pop();
        }
        let lines = pieces
            .into_iter()
            .map(|raw| {
                let record = core::str::from_utf8(raw)
                    .ok()
                    .filter(|l| l.len() <= MAX_LINE && !l.starts_with('#'))
                    .and_then(|l| R::parse(l.strip_suffix('\r').unwrap_or(l)));
                Line {
                    raw: raw.to_vec(),
                    record,
                }
            })
            .collect();
        Table { lines }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for line in &self.lines {
            out.extend_from_slice(&line.raw);
            out.push(b'\n');
        }
        out
    }

    /// Every record that could be understood, in file order.
    pub fn records(&self) -> impl Iterator<Item = &R> {
        self.lines.iter().filter_map(|l| l.record.as_ref())
    }

    /// The first record with this name, which is the one that counts.
    pub fn find(&self, name: &str) -> Option<&R> {
        self.records().find(|r| r.name() == name)
    }

    /// True if any line, damaged or not, starts with this name.
    pub fn mentions(&self, name: &str) -> bool {
        self.lines
            .iter()
            .any(|l| first_field(&l.raw) == name.as_bytes())
    }

    /// The numbers in field `index` of every line, damaged ones included, so
    /// that a number is not given out twice.
    pub fn numbers(&self, index: usize) -> impl Iterator<Item = u32> {
        self.lines.iter().filter_map(move |l| {
            let field = l.raw.split(|&b| b == b':').nth(index)?;
            parse_id(core::str::from_utf8(field).ok()?.trim())
        })
    }

    /// Replace the first record of the same name, or add a line.
    pub fn put(&mut self, record: R) {
        let raw = record.format().into_bytes();
        let old = self
            .lines
            .iter_mut()
            .find(|l| l.record.as_ref().is_some_and(|r| r.name() == record.name()));
        match old {
            Some(line) => {
                *line = Line {
                    raw,
                    record: Some(record),
                }
            }
            None => {
                // A damaged line of this name is superseded.
                self.remove(record.name());
                self.lines.push(Line {
                    raw,
                    record: Some(record),
                });
            }
        }
    }

    /// Remove every line of this name. Returns whether there was one.
    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.lines.len();
        self.lines
            .retain(|l| first_field(&l.raw) != name.as_bytes());
        self.lines.len() != before
    }

    /// Change records in place. `change` says whether it changed one.
    pub fn update(&mut self, mut change: impl FnMut(&mut R) -> bool) -> bool {
        let mut any = false;
        for line in &mut self.lines {
            if let Some(record) = &mut line.record
                && change(record)
            {
                line.raw = record.format().into_bytes();
                any = true;
            }
        }
        any
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damaged_lines_are_kept_and_skipped() {
        let text = b"# comment\nroot:x:0:0:root:/root:/bin/sh\nbroken\nbob:x:abc:1:::\n\
\xff\xfe:x:5:5::/:\n\nalice:x:1000:1000:Alice:/home/alice:/bin/sh\n";
        let table: Table<User> = Table::parse(text);
        let names: Vec<&str> = table.records().map(|u| u.name.as_str()).collect();
        assert_eq!(names, ["root", "alice"]);
        assert_eq!(table.to_bytes(), text);
        assert!(table.mentions("bob"));
        assert!(!table.mentions("al"));
        assert!(table.numbers(2).any(|n| n == 5));
    }

    #[test]
    fn dangerous_numbers_and_names_are_not_accounts() {
        for line in [
            "a:x:4294967295:1::/home/a:/bin/sh",
            "a:x:1:4294967295::/home/a:/bin/sh",
            "a:x:4294967296:1::/home/a:/bin/sh",
            "a:x:+1:1::/home/a:/bin/sh",
            "a:x:-1:1::/home/a:/bin/sh",
            "a:x: 1:1::/home/a:/bin/sh",
            ":x:1:1::/home/a:/bin/sh",
            "../a:x:1:1::/home/a:/bin/sh",
            "a:x:1:1::relative:/bin/sh",
            "a:x:1:1::/home/a",
            "a:x:1:1::/home/a:/bin/sh:extra",
        ] {
            assert!(User::parse(line).is_none(), "{line}");
        }
        assert!(Group::parse("g:x:4294967295:").is_none());
    }

    #[test]
    fn put_and_remove_touch_only_their_name() {
        let mut table: Table<Group> = Table::parse(b"a:x:1:\njunk line\nb:broken\nc:x:3:x,y\n");
        table.put(Group {
            name: "a".into(),
            gid: 1,
            members: vec!["m".into()],
        });
        table.put(Group {
            name: "b".into(),
            gid: 2,
            members: Vec::new(),
        });
        assert_eq!(table.to_bytes(), b"a:x:1:m\njunk line\nc:x:3:x,y\nb:x:2:\n");
        assert!(table.remove("c"));
        assert!(!table.remove("c"));
        assert_eq!(table.to_bytes(), b"a:x:1:m\njunk line\nb:x:2:\n");
    }
}
