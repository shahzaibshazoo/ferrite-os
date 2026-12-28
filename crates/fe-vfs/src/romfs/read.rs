//! Reading an image. Nothing in it is trusted.

use super::{ALIGN, CRC_AT, DIRENT, HEADER, INODE, MAGIC, VERSION, checksum};
use crate::path::check_name;
use alloc::string::{String, ToString};
use alloc::vec;
use core::fmt;
use core::ops::Range;
use fe_abi::fs::PATH_MAX;
use fe_abi::{Errno, PAGE_SIZE, Result};
use fe_hal::fs::{DirEntry, FileSystem, FileType, Ino, NewNode, SetAttr, Stat, StatFs};

/// Why an image was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RomfsError {
    /// Shorter than the header or than the size it claims.
    Truncated,
    /// Not an image of this format.
    Magic,
    /// An image of a version this code does not know.
    Version(u32),
    /// The metadata does not match its checksum.
    Checksum,
    /// The metadata contradicts itself, the text says where.
    Corrupt(&'static str),
}

impl fmt::Display for RomfsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RomfsError::Truncated => f.write_str("image is cut off"),
            RomfsError::Magic => f.write_str("not a romfs image"),
            RomfsError::Version(v) => write!(f, "unknown romfs version {v}"),
            RomfsError::Checksum => f.write_str("romfs checksum does not match"),
            RomfsError::Corrupt(what) => write!(f, "damaged romfs image: {what}"),
        }
    }
}

impl core::error::Error for RomfsError {}

impl From<RomfsError> for Errno {
    fn from(e: RomfsError) -> Errno {
        match e {
            RomfsError::Magic | RomfsError::Version(_) => Errno::EINVAL,
            _ => Errno::EIO,
        }
    }
}

fn array<const N: usize>(image: &[u8], at: usize) -> Option<[u8; N]> {
    image.get(at..at.checked_add(N)?)?.try_into().ok()
}

fn u16_at(image: &[u8], at: usize) -> Option<u16> {
    array(image, at).map(u16::from_le_bytes)
}

fn u32_at(image: &[u8], at: usize) -> Option<u32> {
    array(image, at).map(u32::from_le_bytes)
}

fn u64_at(image: &[u8], at: usize) -> Option<u64> {
    array(image, at).map(u64::from_le_bytes)
}

/// Sizes and positions from the header.
#[derive(Clone, Copy)]
struct Layout {
    inodes: u32,
    entries: u32,
    entries_at: usize,
    strings_at: usize,
    strings_len: usize,
    meta_len: usize,
    data_start: u64,
    size: u64,
}

struct Inode {
    kind: FileType,
    mode: u32,
    uid: u32,
    gid: u32,
    nlink: u32,
    mtime: i64,
    first: u64,
    second: u64,
}

impl Layout {
    fn read(image: &[u8]) -> core::result::Result<Layout, RomfsError> {
        if image.len() < HEADER {
            return Err(RomfsError::Truncated);
        }
        if !image.starts_with(MAGIC) {
            return Err(RomfsError::Magic);
        }
        let field32 = |at| u32_at(image, at).ok_or(RomfsError::Truncated);
        let field64 = |at| u64_at(image, at).ok_or(RomfsError::Truncated);
        let version = field32(8)?;
        if version != VERSION {
            return Err(RomfsError::Version(version));
        }
        let inodes = field32(12)?;
        let entries = field32(16)?;
        let strings_len = field32(20)? as usize;
        let size = field64(24)?;
        let data_start = field64(32)?;
        if size > image.len() as u64 {
            return Err(RomfsError::Truncated);
        }
        let entries_at = (inodes as usize)
            .checked_mul(INODE)
            .and_then(|n| n.checked_add(HEADER));
        let strings_at = (entries as usize)
            .checked_mul(DIRENT)
            .zip(entries_at)
            .and_then(|(n, at)| n.checked_add(at));
        let meta_len = strings_at.and_then(|at| at.checked_add(strings_len));
        let (Some(entries_at), Some(strings_at), Some(meta_len)) =
            (entries_at, strings_at, meta_len)
        else {
            return Err(RomfsError::Corrupt("table sizes"));
        };
        if meta_len as u64 > size
            || data_start != meta_len.next_multiple_of(ALIGN) as u64
            || data_start > size
        {
            return Err(RomfsError::Corrupt("table sizes"));
        }
        Ok(Layout {
            inodes,
            entries,
            entries_at,
            strings_at,
            strings_len,
            meta_len,
            data_start,
            size,
        })
    }

    fn inode(&self, image: &[u8], ino: Ino) -> Option<Inode> {
        let index = ino.checked_sub(1).filter(|&i| i < self.inodes as u64)?;
        let at = HEADER + index as usize * INODE;
        Some(Inode {
            kind: FileType::from_raw(*image.get(at)?)?,
            mode: u16_at(image, at + 2)? as u32,
            uid: u32_at(image, at + 4)?,
            gid: u32_at(image, at + 8)?,
            nlink: u32_at(image, at + 12)?,
            mtime: u64_at(image, at + 16)? as i64,
            first: u64_at(image, at + 24)?,
            second: u64_at(image, at + 32)?,
        })
    }

    /// `len` bytes of the string area.
    fn string<'a>(&self, image: &'a [u8], at: u64, len: u64) -> Option<&'a [u8]> {
        let end = at.checked_add(len)?;
        if end > self.strings_len as u64 {
            return None;
        }
        image.get(self.strings_at + at as usize..self.strings_at + end as usize)
    }

    /// Name and inode number of a directory entry.
    fn dirent<'a>(&self, image: &'a [u8], index: u64) -> Option<(&'a [u8], Ino)> {
        if index >= self.entries as u64 {
            return None;
        }
        let at = self.entries_at + index as usize * DIRENT;
        let name_at = u32_at(image, at)?;
        let name_len = u16_at(image, at + 4)?;
        let ino = u32_at(image, at + 8)?;
        let name = self.string(image, name_at as u64, name_len as u64)?;
        Some((name, ino as Ino))
    }

    /// Checks everything that the reading calls rely on, in one pass.
    fn validate(&self, image: &[u8]) -> core::result::Result<(), RomfsError> {
        let bad = |what| Err(RomfsError::Corrupt(what));
        // True for directories that already have a place in the tree.
        let mut placed = vec![false; self.inodes as usize];
        let mut next_entry = 0;
        for ino in 1..=self.inodes as u64 {
            let Some(inode) = self.inode(image, ino) else {
                return bad("inode kind");
            };
            if inode.mode > 0o7777 {
                return bad("mode");
            }
            match inode.kind {
                FileType::File => {
                    let end = inode.first.checked_add(inode.second);
                    if inode.second != 0
                        && (inode.first < self.data_start
                            || !inode.first.is_multiple_of(ALIGN as u64)
                            || end.is_none_or(|end| end > self.size))
                    {
                        return bad("file data");
                    }
                }
                FileType::Symlink => {
                    let target = self.string(image, inode.first, inode.second);
                    let fine = target.is_some_and(|t| {
                        !t.is_empty()
                            && t.len() <= PATH_MAX
                            && !t.contains(&0)
                            && core::str::from_utf8(t).is_ok()
                    });
                    if !fine {
                        return bad("link target");
                    }
                }
                FileType::Dir => {
                    // Ranges follow each other, so no entry is looked at twice.
                    if inode.first != next_entry || inode.second > self.entries as u64 - next_entry
                    {
                        return bad("directory range");
                    }
                    next_entry += inode.second;
                    let mut last: &[u8] = &[];
                    for index in inode.first..next_entry {
                        let Some((name, child)) = self.dirent(image, index) else {
                            return bad("directory entry");
                        };
                        let text = core::str::from_utf8(name);
                        if text.is_err() || text.is_ok_and(|n| check_name(n).is_err()) {
                            return bad("name");
                        }
                        if name <= last {
                            return bad("name order");
                        }
                        last = name;
                        // The root has no name.
                        if child < 2 {
                            return bad("entry inode");
                        }
                        let Some(found) = self.inode(image, child) else {
                            return bad("entry inode");
                        };
                        if found.kind == FileType::Dir
                            && core::mem::replace(&mut placed[child as usize - 1], true)
                        {
                            return bad("directory with two names");
                        }
                    }
                }
                _ => return bad("inode kind"),
            }
        }
        if next_entry != self.entries as u64 {
            return bad("unused entries");
        }
        if self.inode(image, 1).is_none_or(|i| i.kind != FileType::Dir) {
            return bad("root");
        }
        Ok(())
    }
}

/// A romfs image in memory as a read-only file system.
///
/// `D` holds the bytes, a `&'static [u8]` in the kernel. The whole metadata is
/// checked once by [`Romfs::new`]. Names are found by binary search.
pub struct Romfs<D> {
    image: D,
    layout: Layout,
}

impl<D: AsRef<[u8]> + Send + Sync> Romfs<D> {
    /// Checks the image. It may be longer than the file system inside it.
    pub fn new(image: D) -> core::result::Result<Romfs<D>, RomfsError> {
        let bytes = image.as_ref();
        let layout = Layout::read(bytes)?;
        let stored = u32_at(bytes, CRC_AT).ok_or(RomfsError::Truncated)?;
        let metadata = bytes.get(..layout.meta_len).ok_or(RomfsError::Truncated)?;
        if checksum(metadata) != stored {
            return Err(RomfsError::Checksum);
        }
        layout.validate(bytes)?;
        Ok(Romfs { image, layout })
    }

    /// Bytes the file system takes at the start of the image.
    pub fn image_size(&self) -> u64 {
        self.layout.size
    }

    fn inode(&self, ino: Ino) -> Result<Inode> {
        self.layout
            .inode(self.image.as_ref(), ino)
            .ok_or(Errno::ENOENT)
    }

    fn directory(&self, ino: Ino) -> Result<Range<u64>> {
        let inode = self.inode(ino)?;
        if inode.kind != FileType::Dir {
            return Err(Errno::ENOTDIR);
        }
        Ok(inode.first..inode.first + inode.second)
    }

    /// Where the data of a file lies in the image. The start is a multiple of
    /// 4096, so whole pages can be mapped. An empty file has an empty range.
    pub fn file_range(&self, ino: Ino) -> Result<Range<usize>> {
        let inode = self.inode(ino)?;
        match inode.kind {
            FileType::File if inode.second == 0 => Ok(0..0),
            FileType::File => Ok(inode.first as usize..(inode.first + inode.second) as usize),
            FileType::Dir => Err(Errno::EISDIR),
            _ => Err(Errno::EINVAL),
        }
    }

    /// The data of a file without copying it.
    pub fn file_data(&self, ino: Ino) -> Result<&[u8]> {
        let range = self.file_range(ino)?;
        self.image.as_ref().get(range).ok_or(Errno::EIO)
    }
}

impl<D: AsRef<[u8]> + Send + Sync> FileSystem for Romfs<D> {
    fn root(&self) -> Ino {
        1
    }

    fn lookup(&self, dir: Ino, name: &str) -> Result<Ino> {
        let mut range = self.directory(dir)?;
        while !range.is_empty() {
            let middle = range.start + (range.end - range.start) / 2;
            let (found, ino) = self
                .layout
                .dirent(self.image.as_ref(), middle)
                .ok_or(Errno::EIO)?;
            match found.cmp(name.as_bytes()) {
                core::cmp::Ordering::Less => range.start = middle + 1,
                core::cmp::Ordering::Greater => range.end = middle,
                core::cmp::Ordering::Equal => return Ok(ino),
            }
        }
        Err(Errno::ENOENT)
    }

    fn stat(&self, ino: Ino) -> Result<Stat> {
        let inode = self.inode(ino)?;
        let (size, allocated) = match inode.kind {
            FileType::File => (
                inode.second,
                inode.second.next_multiple_of(PAGE_SIZE as u64),
            ),
            FileType::Dir => (inode.second * 32, 0),
            _ => (inode.second, 0),
        };
        Ok(Stat {
            ino,
            size,
            allocated,
            atime: inode.mtime,
            mtime: inode.mtime,
            ctime: inode.mtime,
            mode: inode.mode,
            nlink: inode.nlink,
            uid: inode.uid,
            gid: inode.gid,
            kind: inode.kind,
            ..Stat::default()
        })
    }

    fn read(&self, ino: Ino, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let data = self.file_data(ino)?;
        let from = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(data.len());
        let count = buf.len().min(data.len() - from);
        buf[..count].copy_from_slice(&data[from..from + count]);
        Ok(count)
    }

    fn readlink(&self, ino: Ino) -> Result<String> {
        let inode = self.inode(ino)?;
        if inode.kind != FileType::Symlink {
            return Err(Errno::EINVAL);
        }
        let target = self
            .layout
            .string(self.image.as_ref(), inode.first, inode.second)
            .and_then(|t| core::str::from_utf8(t).ok())
            .ok_or(Errno::EIO)?;
        Ok(target.to_string())
    }

    fn readdir(
        &self,
        dir: Ino,
        cookie: u64,
        each: &mut dyn FnMut(DirEntry, u64) -> bool,
    ) -> Result<()> {
        let range = self.directory(dir)?;
        let count = range.end - range.start;
        for position in cookie.min(count)..count {
            let (name, ino) = self
                .layout
                .dirent(self.image.as_ref(), range.start + position)
                .ok_or(Errno::EIO)?;
            let entry = DirEntry {
                ino,
                kind: self.inode(ino)?.kind,
                name: core::str::from_utf8(name)
                    .map_err(|_| Errno::EIO)?
                    .to_string(),
            };
            if !each(entry, position + 1) {
                break;
            }
        }
        Ok(())
    }

    fn write(&self, _ino: Ino, _offset: u64, _buf: &[u8], _now: i64) -> Result<usize> {
        Err(Errno::EROFS)
    }

    fn truncate(&self, _ino: Ino, _size: u64, _now: i64) -> Result<()> {
        Err(Errno::EROFS)
    }

    fn create(&self, _dir: Ino, _name: &str, _node: NewNode) -> Result<Ino> {
        Err(Errno::EROFS)
    }

    fn mkdir(&self, _dir: Ino, _name: &str, _node: NewNode) -> Result<Ino> {
        Err(Errno::EROFS)
    }

    fn unlink(&self, _dir: Ino, _name: &str, _now: i64) -> Result<()> {
        Err(Errno::EROFS)
    }

    fn rmdir(&self, _dir: Ino, _name: &str, _now: i64) -> Result<()> {
        Err(Errno::EROFS)
    }

    fn rename(&self, _: Ino, _: &str, _: Ino, _: &str, _: i64) -> Result<()> {
        Err(Errno::EROFS)
    }

    fn symlink(&self, _: Ino, _: &str, _: &str, _: NewNode) -> Result<Ino> {
        Err(Errno::EROFS)
    }

    fn link(&self, _: Ino, _: Ino, _: &str, _: i64) -> Result<()> {
        Err(Errno::EROFS)
    }

    fn set_attr(&self, _ino: Ino, _attr: SetAttr, _now: i64) -> Result<()> {
        Err(Errno::EROFS)
    }

    fn statfs(&self) -> Result<StatFs> {
        let mut info = StatFs {
            total_bytes: self.layout.size,
            total_inodes: self.layout.inodes as u64,
            block_size: PAGE_SIZE as u32,
            flags: 1,
            ..StatFs::default()
        };
        fe_abi::sys::set_text(&mut info.fs_type, "romfs");
        Ok(info)
    }

    fn sync(&self) -> Result<()> {
        Ok(())
    }
}
