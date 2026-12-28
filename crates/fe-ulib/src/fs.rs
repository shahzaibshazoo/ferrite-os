//! Files and directories. The names follow `std::fs`, paths are `&str`.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;

use crate::abi;
use crate::abi::fs::{NAME_MAX, open as oflags};
use crate::io::{self, Read, Seek, SeekFrom, Write};
use crate::poll::{AsFd, OwnedFd, RawFd};
use crate::time::SystemTime;
use crate::{Errno, Result, back, path};

pub use crate::abi::fs::{Stat, StatFs};

/// Flag of [`mount`]: nothing may be written.
pub const MOUNT_READ_ONLY: u32 = 1;

/// How many symbolic links are followed before giving up, as in the kernel.
const MAX_LINKS: usize = 40;

/// The kind of a file.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct FileType(abi::fs::FileType);

impl FileType {
    /// A directory.
    pub fn is_dir(&self) -> bool {
        self.0 == abi::fs::FileType::Dir
    }
    /// A regular file.
    pub fn is_file(&self) -> bool {
        self.0 == abi::fs::FileType::File
    }
    /// A symbolic link.
    pub fn is_symlink(&self) -> bool {
        self.0 == abi::fs::FileType::Symlink
    }
    /// All the kinds, including devices, pipes and sockets.
    pub fn kind(&self) -> abi::fs::FileType {
        self.0
    }
}

/// The permission bits of a file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Permissions(u32);

impl Permissions {
    /// From Unix mode bits such as `0o644`.
    pub fn from_mode(mode: u32) -> Permissions {
        Permissions(mode & 0o7777)
    }
    /// The mode bits.
    pub fn mode(&self) -> u32 {
        self.0
    }
    /// Replace the mode bits.
    pub fn set_mode(&mut self, mode: u32) {
        self.0 = mode & 0o7777;
    }
    /// True if nobody may write.
    pub fn readonly(&self) -> bool {
        self.0 & 0o222 == 0
    }
    /// Take away all write bits, or give the owner the write bit back.
    pub fn set_readonly(&mut self, readonly: bool) {
        if readonly {
            self.0 &= !0o222;
        } else {
            self.0 |= 0o200;
        }
    }
}

/// What is known about a file.
#[derive(Clone, Copy, Debug)]
pub struct Metadata(Stat);

#[allow(clippy::len_without_is_empty)]
impl Metadata {
    /// The size in bytes.
    pub fn len(&self) -> u64 {
        self.0.size
    }
    /// The space taken on the disk in bytes.
    pub fn allocated(&self) -> u64 {
        self.0.allocated
    }
    /// The kind of file.
    pub fn file_type(&self) -> FileType {
        FileType(self.0.kind)
    }
    /// A directory.
    pub fn is_dir(&self) -> bool {
        self.file_type().is_dir()
    }
    /// A regular file.
    pub fn is_file(&self) -> bool {
        self.file_type().is_file()
    }
    /// A symbolic link. Only [`symlink_metadata`] can say yes.
    pub fn is_symlink(&self) -> bool {
        self.file_type().is_symlink()
    }
    /// The permission bits.
    pub fn permissions(&self) -> Permissions {
        Permissions::from_mode(self.0.mode)
    }
    /// The permission bits as a number.
    pub fn mode(&self) -> u32 {
        self.0.mode
    }
    /// The owner.
    pub fn uid(&self) -> u32 {
        self.0.uid
    }
    /// The group.
    pub fn gid(&self) -> u32 {
        self.0.gid
    }
    /// The number of names of the file.
    pub fn nlink(&self) -> u32 {
        self.0.nlink
    }
    /// The number of the file within its file system.
    pub fn ino(&self) -> u64 {
        self.0.ino
    }
    /// The number of the mounted file system.
    pub fn dev(&self) -> u32 {
        self.0.dev
    }
    /// When the contents last changed.
    pub fn modified(&self) -> Result<SystemTime> {
        Ok(SystemTime::from_unix_nanos(self.0.mtime))
    }
    /// When the file was last read.
    pub fn accessed(&self) -> Result<SystemTime> {
        Ok(SystemTime::from_unix_nanos(self.0.atime))
    }
    /// When the contents or the attributes last changed.
    pub fn changed(&self) -> Result<SystemTime> {
        Ok(SystemTime::from_unix_nanos(self.0.ctime))
    }
    /// The record as the kernel gave it.
    pub fn stat(&self) -> &Stat {
        &self.0
    }
}

/// How to open a file. See `std::fs::OpenOptions`.
#[derive(Clone, Debug)]
pub struct OpenOptions {
    read: bool,
    write: bool,
    append: bool,
    truncate: bool,
    create: bool,
    create_new: bool,
    mode: u32,
    flags: u32,
}

impl Default for OpenOptions {
    fn default() -> Self {
        OpenOptions::new()
    }
}

impl OpenOptions {
    /// Nothing selected. New files get the mode `0o644`.
    pub fn new() -> OpenOptions {
        OpenOptions {
            read: false,
            write: false,
            append: false,
            truncate: false,
            create: false,
            create_new: false,
            mode: 0o644,
            flags: 0,
        }
    }
    /// Allow reading.
    pub fn read(&mut self, yes: bool) -> &mut Self {
        self.read = yes;
        self
    }
    /// Allow writing.
    pub fn write(&mut self, yes: bool) -> &mut Self {
        self.write = yes;
        self
    }
    /// Every write goes to the end of the file.
    pub fn append(&mut self, yes: bool) -> &mut Self {
        self.append = yes;
        self
    }
    /// Empty the file on opening.
    pub fn truncate(&mut self, yes: bool) -> &mut Self {
        self.truncate = yes;
        self
    }
    /// Create the file if it is not there.
    pub fn create(&mut self, yes: bool) -> &mut Self {
        self.create = yes;
        self
    }
    /// Create the file and fail with `EEXIST` if it is there.
    pub fn create_new(&mut self, yes: bool) -> &mut Self {
        self.create_new = yes;
        self
    }
    /// The mode of a file that gets created.
    pub fn mode(&mut self, mode: u32) -> &mut Self {
        self.mode = mode & 0o7777;
        self
    }
    /// Extra flags from [`abi::fs::open`], such as
    /// `NOFOLLOW`, `NONBLOCK` or `DIRECTORY`.
    pub fn custom_flags(&mut self, flags: u32) -> &mut Self {
        self.flags = flags;
        self
    }

    /// The flags for the system call. The combinations that `std` refuses give
    /// `EINVAL`.
    fn to_flags(&self) -> Result<u32> {
        let writing = self.write || self.append;
        if !self.read && !writing {
            return Err(Errno::EINVAL);
        }
        if !writing && (self.truncate || self.create || self.create_new) {
            return Err(Errno::EINVAL);
        }
        if self.append && self.truncate && !self.create_new {
            return Err(Errno::EINVAL);
        }
        let mut flags = self.flags | oflags::CLOEXEC;
        for (on, flag) in [
            (self.read, oflags::READ),
            (writing, oflags::WRITE),
            (self.append, oflags::APPEND),
            (self.create || self.create_new, oflags::CREATE),
            (self.create_new, oflags::EXCL),
            (self.truncate && !self.create_new, oflags::TRUNC),
        ] {
            if on {
                flags |= flag;
            }
        }
        Ok(flags)
    }

    /// Open the file.
    pub fn open(&self, path: &str) -> Result<File> {
        let flags = self.to_flags()?;
        loop {
            match back::open(path, flags, self.mode) {
                Err(Errno::EINTR) => {}
                other => return other.map(|fd| File(OwnedFd::new(fd))),
            }
        }
    }
}

/// An open file. It is closed when dropped.
#[derive(Debug)]
pub struct File(OwnedFd);

impl File {
    /// Open for reading.
    pub fn open(path: &str) -> Result<File> {
        OpenOptions::new().read(true).open(path)
    }
    /// Create or empty the file and open it for writing.
    pub fn create(path: &str) -> Result<File> {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
    }
    /// Create a file that must not exist yet, for reading and writing.
    pub fn create_new(path: &str) -> Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)
    }
    /// An empty set of [`OpenOptions`].
    pub fn options() -> OpenOptions {
        OpenOptions::new()
    }
    /// What is known about the open file.
    pub fn metadata(&self) -> Result<Metadata> {
        back::fstat(self.0.as_raw_fd()).map(Metadata)
    }
    /// Cut the file off or extend it with zeros.
    pub fn set_len(&self, size: u64) -> Result<()> {
        back::ftruncate(self.0.as_raw_fd(), size)
    }
    /// Wait until contents and attributes are on the disk.
    pub fn sync_all(&self) -> Result<()> {
        back::fsync(self.0.as_raw_fd())
    }
    /// The same as [`File::sync_all`].
    pub fn sync_data(&self) -> Result<()> {
        self.sync_all()
    }
    /// A second handle that shares the position.
    pub fn try_clone(&self) -> Result<File> {
        self.0.try_clone().map(File)
    }
    /// Read at a position without moving.
    pub fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<usize> {
        back::pread(self.0.as_raw_fd(), buf, offset)
    }
    /// Write at a position without moving.
    pub fn write_at(&self, buf: &[u8], offset: u64) -> Result<usize> {
        back::pwrite(self.0.as_raw_fd(), buf, offset)
    }

    fn seek_to(&self, to: SeekFrom) -> Result<u64> {
        let fd = self.0.as_raw_fd();
        match to {
            SeekFrom::Start(n) => back::lseek(
                fd,
                i64::try_from(n).map_err(|_| Errno::EINVAL)?,
                abi::fs::SEEK_SET,
            ),
            SeekFrom::Current(n) => back::lseek(fd, n, abi::fs::SEEK_CUR),
            SeekFrom::End(n) => back::lseek(fd, n, abi::fs::SEEK_END),
        }
    }
}

impl Read for File {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        back::read(self.0.as_raw_fd(), buf)
    }
}

impl Read for &File {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        back::read(self.0.as_raw_fd(), buf)
    }
}

impl Write for File {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        back::write(self.0.as_raw_fd(), buf)
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

impl Write for &File {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        back::write(self.0.as_raw_fd(), buf)
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

impl Seek for File {
    fn seek(&mut self, to: SeekFrom) -> Result<u64> {
        self.seek_to(to)
    }
}

impl Seek for &File {
    fn seek(&mut self, to: SeekFrom) -> Result<u64> {
        self.seek_to(to)
    }
}

impl AsFd for File {
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

impl From<OwnedFd> for File {
    fn from(fd: OwnedFd) -> File {
        File(fd)
    }
}

impl From<File> for OwnedFd {
    fn from(file: File) -> OwnedFd {
        file.0
    }
}

/// What is known about the file, following symbolic links.
pub fn metadata(path: &str) -> Result<Metadata> {
    back::stat(path, true).map(Metadata)
}

/// What is known about the path itself, even if it is a symbolic link.
pub fn symlink_metadata(path: &str) -> Result<Metadata> {
    back::stat(path, false).map(Metadata)
}

/// True if the path leads to something.
pub fn exists(path: &str) -> bool {
    metadata(path).is_ok()
}

/// Like [`exists`], but errors other than "not there" are passed on.
pub fn try_exists(path: &str) -> Result<bool> {
    match metadata(path) {
        Ok(_) => Ok(true),
        Err(Errno::ENOENT) => Ok(false),
        Err(e) => Err(e),
    }
}

/// The whole contents of a file.
pub fn read(path: &str) -> Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let mut out = Vec::new();
    // The size is only a hint: files under /proc report 0.
    if let Ok(size) = file.metadata().map(|m| m.len()) {
        let size = usize::try_from(size).map_err(|_| Errno::ENOMEM)?;
        out.try_reserve_exact(size).map_err(|_| Errno::ENOMEM)?;
    }
    file.read_to_end(&mut out)?;
    Ok(out)
}

/// The whole contents of a file as text, `EINVAL` if it is not UTF-8.
pub fn read_to_string(path: &str) -> Result<String> {
    String::from_utf8(read(path)?).map_err(|_| Errno::EINVAL)
}

/// Create or replace a file with these contents. A crash can leave it partly
/// written, see [`write_atomic`].
pub fn write(path: &str, contents: impl AsRef<[u8]>) -> Result<()> {
    File::create(path)?.write_all(contents.as_ref())
}

/// Follow the chain of symbolic links at the end of a path, also when the last
/// one points to nothing.
fn follow_links(start: &str) -> Result<String> {
    let mut at = String::from(start);
    for _ in 0..MAX_LINKS {
        match symlink_metadata(&at) {
            Ok(m) if m.is_symlink() => {
                let target = read_link(&at)?;
                at = path::join(path::parent(&at).unwrap_or(""), &target);
            }
            Ok(_) | Err(Errno::ENOENT) => return Ok(at),
            Err(e) => return Err(e),
        }
    }
    Err(Errno::ELOOP)
}

/// Replace a file so that after a crash it holds either the old contents or the
/// new ones: they are written to a new file beside it, flushed to the disk and
/// renamed over the old one.
///
/// An existing file keeps its mode, and its owner if the caller may set it. A
/// new file gets mode `0o644`. A symbolic link stays and its target is
/// replaced.
pub fn write_atomic(path: &str, contents: impl AsRef<[u8]>) -> Result<()> {
    replace(path, contents.as_ref(), None)
}

/// [`write_atomic`] with a mode that the file gets in any case, for example
/// `0o600` for secrets. The contents are never readable by others, not even
/// for a moment.
pub fn write_atomic_mode(path: &str, contents: impl AsRef<[u8]>, mode: u32) -> Result<()> {
    replace(path, contents.as_ref(), Some(mode & 0o7777))
}

/// Set the mode, except on a file system without permissions such as FAT,
/// where there is none to set.
fn set_mode_where_possible(path: &str, mode: u32) -> Result<()> {
    match back::chmod(path, mode) {
        Err(Errno::EOPNOTSUPP) => Ok(()),
        other => other,
    }
}

fn replace(path: &str, contents: &[u8], mode: Option<u32>) -> Result<()> {
    let target = follow_links(path)?;
    let old = match metadata(&target) {
        Ok(m) if m.is_dir() => return Err(Errno::EISDIR),
        Ok(m) if !m.is_file() => return Err(Errno::EINVAL),
        Ok(m) => Some(m),
        Err(Errno::ENOENT) => None,
        Err(e) => return Err(e),
    };
    let name = path::file_name(&target).ok_or(Errno::EINVAL)?;
    let directory = match path::parent(&target) {
        Some("") | None => ".",
        Some(d) => d,
    };
    // Room for the dot, the number and the ending within a file name.
    let mut keep = name.len().min(NAME_MAX - 32);
    while !name.is_char_boundary(keep) {
        keep -= 1;
    }
    let (temporary, mut file) = loop {
        let candidate = path::join(
            directory,
            &alloc::format!(".{}.{:016x}.tmp", &name[..keep], crate::rand::u64()),
        );
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(file) => break (candidate, file),
            Err(Errno::EEXIST) => {}
            Err(e) => return Err(e),
        }
    };
    let result = (|| {
        file.write_all(contents)?;
        if let Some(old) = &old {
            // Only root may give a file away. The mode still protects it.
            match back::chown(&temporary, old.uid(), old.gid()) {
                Ok(()) | Err(Errno::EPERM | Errno::EOPNOTSUPP) => {}
                Err(e) => return Err(e),
            }
        }
        let mode = mode.or(old.map(|m| m.mode())).unwrap_or(0o644);
        set_mode_where_possible(&temporary, mode)?;
        file.sync_all()?;
        back::rename(&temporary, &target)
    })();
    if result.is_err() {
        let _ = back::unlink(&temporary);
        return result;
    }
    // Make the new name durable too. The file is already in place, so a
    // failure here must not be reported as "not written".
    if let Ok(dir) = File::open(directory) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// The entries of a directory, see [`read_dir`].
pub struct ReadDir {
    dir: back::Dir,
    path: Arc<str>,
}

/// One entry of a directory.
#[derive(Clone)]
pub struct DirEntry {
    directory: Arc<str>,
    name: String,
    ino: u64,
    kind: Option<abi::fs::FileType>,
}

impl DirEntry {
    /// The directory path with the name.
    pub fn path(&self) -> String {
        path::join(&self.directory, &self.name)
    }
    /// The name alone.
    pub fn file_name(&self) -> String {
        self.name.clone()
    }
    /// The number of the file.
    pub fn ino(&self) -> u64 {
        self.ino
    }
    /// What is known about the entry itself, without following a link.
    pub fn metadata(&self) -> Result<Metadata> {
        symlink_metadata(&self.path())
    }
    /// The kind of the entry, without following a link.
    pub fn file_type(&self) -> Result<FileType> {
        match self.kind {
            Some(kind) => Ok(FileType(kind)),
            None => self.metadata().map(|m| m.file_type()),
        }
    }
}

impl fmt::Debug for DirEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DirEntry({:?})", self.path())
    }
}

impl Iterator for ReadDir {
    type Item = Result<DirEntry>;
    fn next(&mut self) -> Option<Result<DirEntry>> {
        Some(self.dir.next_entry()?.map(|(ino, kind, name)| DirEntry {
            directory: self.path.clone(),
            name,
            ino,
            kind,
        }))
    }
}

impl fmt::Debug for ReadDir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ReadDir({:?})", self.path)
    }
}

/// List a directory, without `.` and `..`, in the order of the file system.
pub fn read_dir(path: &str) -> Result<ReadDir> {
    Ok(ReadDir {
        dir: back::open_dir(path)?,
        path: path.into(),
    })
}

/// Create one directory with mode `0o755`.
pub fn create_dir(path: &str) -> Result<()> {
    back::mkdir(path, 0o755)
}

/// Create a directory and every missing directory above it.
pub fn create_dir_all(path: &str) -> Result<()> {
    if path.is_empty() {
        return Ok(());
    }
    let mut missing = Vec::new();
    let mut at = path;
    loop {
        match create_dir(at) {
            Ok(()) => break,
            Err(Errno::ENOENT) => {
                missing.push(at);
                match path::parent(at) {
                    Some(up) if !up.is_empty() => at = up,
                    _ => return Err(Errno::ENOENT),
                }
            }
            Err(e) => {
                if metadata(at).is_ok_and(|m| m.is_dir()) {
                    break;
                }
                return Err(e);
            }
        }
    }
    while let Some(dir) = missing.pop() {
        match create_dir(dir) {
            // Someone else may have made it in the meantime.
            Err(e) if !metadata(dir).is_ok_and(|m| m.is_dir()) => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

/// Remove a file or a symbolic link.
pub fn remove_file(path: &str) -> Result<()> {
    back::unlink(path)
}

/// Remove an empty directory.
pub fn remove_dir(path: &str) -> Result<()> {
    back::rmdir(path)
}

/// Remove a directory with everything in it. Symbolic links are removed, not
/// followed.
///
/// Do not use this as root on a tree that another user can change while it
/// runs: the system has no way to hold on to the directories being walked.
pub fn remove_dir_all(path: &str) -> Result<()> {
    if symlink_metadata(path)?.is_symlink() {
        return remove_file(path);
    }
    // A list instead of recursion, so a very deep tree cannot exhaust the stack.
    // The flag says that the contents have been dealt with.
    let mut work: Vec<(String, bool)> = Vec::new();
    work.push((path.into(), false));
    while let Some((at, emptied)) = work.pop() {
        if emptied {
            remove_dir(&at)?;
            continue;
        }
        let entries: Vec<DirEntry> = read_dir(&at)?.collect::<Result<_>>()?;
        work.push((at, true));
        for entry in entries {
            if entry.file_type()?.is_dir() {
                work.push((entry.path(), false));
            } else {
                match remove_file(&entry.path()) {
                    Ok(()) | Err(Errno::ENOENT) => {}
                    Err(e) => return Err(e),
                }
            }
        }
    }
    Ok(())
}

/// Give a file or directory another name, replacing what is there. Fails with
/// `EXDEV` across file systems.
pub fn rename(from: &str, to: &str) -> Result<()> {
    back::rename(from, to)
}

/// Copy the contents and the mode of a file and return the number of bytes.
/// Copying a file onto itself is refused with `EINVAL`.
pub fn copy(from: &str, to: &str) -> Result<u64> {
    let mut source = File::open(from)?;
    let meta = source.metadata()?;
    if meta.is_dir() {
        return Err(Errno::EISDIR);
    }
    if let Ok(there) = metadata(to)
        && there.ino() == meta.ino()
        && there.dev() == meta.dev()
    {
        return Err(Errno::EINVAL);
    }
    let mut target = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(meta.mode())
        .open(to)?;
    let count = io::copy(&mut source, &mut target)?;
    // Devices and pipes keep their own mode.
    if target.metadata()?.is_file() {
        set_mode_where_possible(to, meta.mode())?;
    }
    Ok(count)
}

/// Change the permission bits.
pub fn set_permissions(path: &str, permissions: Permissions) -> Result<()> {
    back::chmod(path, permissions.mode())
}

/// Change owner and group. `None` keeps the value.
pub fn chown(path: &str, uid: Option<u32>, gid: Option<u32>) -> Result<()> {
    let keep = abi::process::KEEP_ID;
    back::chown(path, uid.unwrap_or(keep), gid.unwrap_or(keep))
}

/// Create the symbolic link `link` that points to `target`.
pub fn symlink(target: &str, link: &str) -> Result<()> {
    back::symlink(target, link)
}

/// Where a symbolic link points.
pub fn read_link(path: &str) -> Result<String> {
    back::readlink(path)
}

/// Give an existing file a second name.
pub fn hard_link(original: &str, link: &str) -> Result<()> {
    back::link(original, link)
}

/// The absolute path of what `path` names, with every symbolic link, `.` and
/// `..` resolved. It must exist.
pub fn canonicalize(path: &str) -> Result<String> {
    if path.is_empty() {
        return Err(Errno::ENOENT);
    }
    let full = if path::is_absolute(path) {
        String::from(path)
    } else {
        path::join(&crate::env::current_dir()?, path)
    };
    let mut todo: VecDeque<String> = full.split('/').map(String::from).collect();
    let mut done = String::from("/");
    let mut links = 0;
    while let Some(name) = todo.pop_front() {
        match name.as_str() {
            "" | "." => {}
            // `done` has no links in it, so its text parent is its real parent.
            ".." => done = path::parent(&done).unwrap_or("/").into(),
            _ => {
                let next = path::join(&done, &name);
                let meta = symlink_metadata(&next)?;
                if meta.is_symlink() {
                    links += 1;
                    if links > MAX_LINKS {
                        return Err(Errno::ELOOP);
                    }
                    let target = read_link(&next)?;
                    if path::is_absolute(&target) {
                        done = "/".into();
                    }
                    for part in target.split('/').rev() {
                        todo.push_front(part.into());
                    }
                } else {
                    // Anything after a name, even a slash, needs a directory.
                    if !todo.is_empty() && !meta.is_dir() {
                        return Err(Errno::ENOTDIR);
                    }
                    done = next;
                }
            }
        }
    }
    Ok(done)
}

/// Set the times of the last access and of the last change of contents.
/// `None` keeps a time.
pub fn set_times(
    path: &str,
    accessed: Option<SystemTime>,
    modified: Option<SystemTime>,
) -> Result<()> {
    let now = metadata(path)?;
    let atime = accessed.map_or(now.stat().atime, |t| t.unix_nanos());
    let mtime = modified.map_or(now.stat().mtime, |t| t.unix_nanos());
    back::utimens(path, atime, mtime)
}

/// Size and free space of the file system that holds `path`.
pub fn statfs(path: &str) -> Result<StatFs> {
    back::statfs(path)
}

/// Write every changed block to its device.
pub fn sync() -> Result<()> {
    back::sync()
}

/// Mount a file system. `fs_type` is "ext2", "fat", "tmpfs" or "bind", `flags`
/// is 0 or [`MOUNT_READ_ONLY`]. Root only, and refused on the laptop.
pub fn mount(source: &str, target: &str, fs_type: &str, flags: u32) -> Result<()> {
    back::mount(source, target, fs_type, flags)
}

/// Unmount a file system. Root only, and refused on the laptop.
pub fn umount(target: &str) -> Result<()> {
    back::umount(target)
}

#[cfg(test)]
mod tests;
