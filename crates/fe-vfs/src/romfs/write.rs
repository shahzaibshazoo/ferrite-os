//! Building an image.

use super::{ALIGN, CRC_AT, DIRENT, HEADER, INODE, MAGIC, VERSION, checksum};
use crate::path::check_name;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;
use fe_abi::fs::{FileType, PATH_MAX};

/// What an [`Entry`] is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    /// A directory.
    Dir,
    /// A regular file with its data.
    File(Vec<u8>),
    /// A symbolic link with its target.
    Symlink(String),
}

/// One object to put into an image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Path inside the image, with or without a leading slash. "/" is the root.
    pub path: String,
    /// Directory, file or link.
    pub content: Content,
    /// Permission bits, `0o7777`.
    pub mode: u32,
    /// Owner.
    pub uid: u32,
    /// Group.
    pub gid: u32,
    /// Modification time in nanoseconds since 1970.
    pub mtime: i64,
}

impl Entry {
    fn new(path: &str, mode: u32, content: Content) -> Entry {
        Entry {
            path: path.to_string(),
            content,
            mode,
            uid: 0,
            gid: 0,
            mtime: 0,
        }
    }

    /// A directory, mode 755, owned by root.
    pub fn dir(path: &str) -> Entry {
        Entry::new(path, 0o755, Content::Dir)
    }

    /// A file, mode 644, owned by root.
    pub fn file(path: &str, data: impl Into<Vec<u8>>) -> Entry {
        Entry::new(path, 0o644, Content::File(data.into()))
    }

    /// A symbolic link to `target`.
    pub fn symlink(path: &str, target: &str) -> Entry {
        Entry::new(path, 0o777, Content::Symlink(target.to_string()))
    }

    /// The same entry with other permission bits.
    pub fn mode(mut self, mode: u32) -> Entry {
        self.mode = mode;
        self
    }

    /// The same entry with another owner and group.
    pub fn owner(mut self, uid: u32, gid: u32) -> Entry {
        self.uid = uid;
        self.gid = gid;
        self
    }

    /// The same entry with a modification time.
    pub fn mtime(mut self, mtime: i64) -> Entry {
        self.mtime = mtime;
        self
    }
}

/// Why an image could not be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildErrorKind {
    /// A part of the path is ".", "..", too long or holds a zero byte.
    Name,
    /// The path was given twice.
    Duplicate,
    /// Something that is not a directory is used as one.
    NotADirectory,
    /// A link target that is empty, too long or holds a zero byte.
    Target,
    /// More objects or text than the format can count.
    TooLarge,
}

/// The entry that stopped [`build`] and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildError {
    /// Path of the entry.
    pub path: String,
    /// What is wrong with it.
    pub kind: BuildErrorKind,
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self.kind {
            BuildErrorKind::Name => "invalid name",
            BuildErrorKind::Duplicate => "given twice",
            BuildErrorKind::NotADirectory => "parent is not a directory",
            BuildErrorKind::Target => "invalid link target",
            BuildErrorKind::TooLarge => "image too large",
        };
        write!(f, "{}: {what}", self.path)
    }
}

impl core::error::Error for BuildError {}

struct Node<'a> {
    /// None for directories that only appear as part of a path.
    entry: Option<&'a Entry>,
    children: BTreeMap<&'a str, usize>,
}

impl Node<'_> {
    fn kind(&self) -> FileType {
        match self.entry.map(|e| &e.content) {
            None | Some(Content::Dir) => FileType::Dir,
            Some(Content::File(_)) => FileType::File,
            Some(Content::Symlink(_)) => FileType::Symlink,
        }
    }
}

/// The entries as a tree, node 0 being the root.
fn tree(entries: &[Entry]) -> Result<Vec<Node<'_>>, BuildError> {
    let mut nodes = vec![Node {
        entry: None,
        children: BTreeMap::new(),
    }];
    for entry in entries {
        let fail = |kind| BuildError {
            path: entry.path.clone(),
            kind,
        };
        if let Content::Symlink(target) = &entry.content
            && (target.is_empty() || target.len() > PATH_MAX || target.contains('\0'))
        {
            return Err(fail(BuildErrorKind::Target));
        }
        let mut at = 0;
        for name in entry.path.split('/').filter(|p| !p.is_empty()) {
            check_name(name).map_err(|_| fail(BuildErrorKind::Name))?;
            if nodes[at].kind() != FileType::Dir {
                return Err(fail(BuildErrorKind::NotADirectory));
            }
            at = match nodes[at].children.get(name) {
                Some(&child) => child,
                None => {
                    let child = nodes.len();
                    nodes.push(Node {
                        entry: None,
                        children: BTreeMap::new(),
                    });
                    nodes[at].children.insert(name, child);
                    child
                }
            };
        }
        if nodes[at].entry.is_some() {
            return Err(fail(BuildErrorKind::Duplicate));
        }
        if !nodes[at].children.is_empty() && entry.content != Content::Dir {
            return Err(fail(BuildErrorKind::NotADirectory));
        }
        if at == 0 && entry.content != Content::Dir {
            return Err(fail(BuildErrorKind::NotADirectory));
        }
        nodes[at].entry = Some(entry);
    }
    Ok(nodes)
}

fn put(image: &mut [u8], at: usize, bytes: &[u8]) {
    image[at..at + bytes.len()].copy_from_slice(bytes);
}

/// Makes an image from a list of entries, in any order.
///
/// Directories that are only named as part of a path are created with mode
/// 755, owned by root. The result depends only on the entries, not on their order.
pub fn build(entries: &[Entry]) -> Result<Vec<u8>, BuildError> {
    let nodes = tree(entries)?;
    let too_large = || BuildError {
        path: "/".to_string(),
        kind: BuildErrorKind::TooLarge,
    };
    let count = u32::try_from(nodes.len()).map_err(|_| too_large())?;

    // Inode numbers are given level by level: order[n] is the node with number n + 1.
    let mut order = vec![0];
    let mut number = vec![0u32; nodes.len()];
    number[0] = 1;
    let mut next = 0;
    while next < order.len() {
        for &child in nodes[order[next]].children.values() {
            order.push(child);
            number[child] = order.len() as u32;
        }
        next += 1;
    }

    let mut strings: Vec<u8> = Vec::new();
    let mut dirents: Vec<u8> = Vec::new();
    // For each inode the two 64 bit fields, file data offsets still relative.
    let mut fields = Vec::with_capacity(order.len());
    let mut data_len = 0usize;
    let mut entry_count = 0u32;
    for &index in &order {
        let node = &nodes[index];
        let pair = match node.entry.map(|e| &e.content) {
            Some(Content::File(data)) => {
                let at = data_len;
                data_len += data.len().next_multiple_of(ALIGN);
                (at as u64, data.len() as u64)
            }
            Some(Content::Symlink(target)) => {
                let at = strings.len();
                strings.extend_from_slice(target.as_bytes());
                (at as u64, target.len() as u64)
            }
            Some(Content::Dir) | None => {
                let first = entry_count;
                for (name, &child) in &node.children {
                    let at = u32::try_from(strings.len()).map_err(|_| too_large())?;
                    strings.extend_from_slice(name.as_bytes());
                    dirents.extend_from_slice(&at.to_le_bytes());
                    dirents.extend_from_slice(&(name.len() as u16).to_le_bytes());
                    dirents.extend_from_slice(&[0; 2]);
                    dirents.extend_from_slice(&number[child].to_le_bytes());
                    entry_count += 1;
                }
                (first as u64, node.children.len() as u64)
            }
        };
        fields.push(pair);
    }
    let strings_len = u32::try_from(strings.len()).map_err(|_| too_large())?;

    let meta_len = HEADER + order.len() * INODE + entry_count as usize * DIRENT + strings.len();
    debug_assert_eq!(dirents.len(), entry_count as usize * DIRENT);
    let data_start = meta_len.next_multiple_of(ALIGN);
    let size = data_start + data_len;
    let mut image = vec![0; size];

    put(&mut image, 0, MAGIC);
    put(&mut image, 8, &VERSION.to_le_bytes());
    put(&mut image, 12, &count.to_le_bytes());
    put(&mut image, 16, &entry_count.to_le_bytes());
    put(&mut image, 20, &strings_len.to_le_bytes());
    put(&mut image, 24, &(size as u64).to_le_bytes());
    put(&mut image, 32, &(data_start as u64).to_le_bytes());

    for (i, (&index, &(mut first, second))) in order.iter().zip(&fields).enumerate() {
        let node = &nodes[index];
        let (mode, uid, gid, mtime) = node
            .entry
            .map_or((0o755, 0, 0, 0), |e| (e.mode, e.uid, e.gid, e.mtime));
        let nlink = if node.kind() == FileType::Dir {
            let subdirs = node
                .children
                .values()
                .filter(|&&c| nodes[c].kind() == FileType::Dir)
                .count();
            2 + subdirs as u32
        } else {
            1
        };
        if let Some(Content::File(data)) = node.entry.map(|e| &e.content) {
            if data.is_empty() {
                first = 0;
            } else {
                first += data_start as u64;
                put(&mut image, first as usize, data);
            }
        }
        let at = HEADER + i * INODE;
        image[at] = node.kind() as u8;
        put(&mut image, at + 2, &((mode & 0o7777) as u16).to_le_bytes());
        put(&mut image, at + 4, &uid.to_le_bytes());
        put(&mut image, at + 8, &gid.to_le_bytes());
        put(&mut image, at + 12, &nlink.to_le_bytes());
        put(&mut image, at + 16, &mtime.to_le_bytes());
        put(&mut image, at + 24, &first.to_le_bytes());
        put(&mut image, at + 32, &second.to_le_bytes());
    }
    let dirents_at = HEADER + order.len() * INODE;
    put(&mut image, dirents_at, &dirents);
    put(&mut image, dirents_at + dirents.len(), &strings);
    let crc = checksum(&image[..meta_len]);
    put(&mut image, CRC_AT, &crc.to_le_bytes());
    Ok(image)
}
