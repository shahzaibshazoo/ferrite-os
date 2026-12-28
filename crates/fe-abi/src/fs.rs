//! Files, directories and polling.

/// Flags for `OPEN`. READ and WRITE can be combined.
pub mod open {
    pub const READ: u32 = 1;
    pub const WRITE: u32 = 2;
    pub const APPEND: u32 = 4;
    pub const CREATE: u32 = 8;
    pub const EXCL: u32 = 16;
    pub const TRUNC: u32 = 32;
    pub const DIRECTORY: u32 = 64;
    pub const NONBLOCK: u32 = 128;
    pub const CLOEXEC: u32 = 256;
    pub const NOFOLLOW: u32 = 512;
}

pub const SEEK_SET: u32 = 0;
pub const SEEK_CUR: u32 = 1;
pub const SEEK_END: u32 = 2;

/// Flag for `STAT`.
pub const STAT_NOFOLLOW: u32 = 1;

pub const NAME_MAX: usize = 255;
pub const PATH_MAX: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Default)]
#[repr(u8)]
pub enum FileType {
    #[default]
    File = 1,
    Dir = 2,
    CharDev = 3,
    BlockDev = 4,
    Pipe = 5,
    Socket = 6,
    Symlink = 7,
}

impl FileType {
    pub fn from_raw(v: u8) -> Option<FileType> {
        Some(match v {
            1 => FileType::File,
            2 => FileType::Dir,
            3 => FileType::CharDev,
            4 => FileType::BlockDev,
            5 => FileType::Pipe,
            6 => FileType::Socket,
            7 => FileType::Symlink,
            _ => return None,
        })
    }
    /// The letter `ls -l` prints.
    pub fn letter(self) -> char {
        match self {
            FileType::File => '-',
            FileType::Dir => 'd',
            FileType::CharDev => 'c',
            FileType::BlockDev => 'b',
            FileType::Pipe => 'p',
            FileType::Socket => 's',
            FileType::Symlink => 'l',
        }
    }
}

/// Times are nanoseconds since 1970.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Stat {
    pub ino: u64,
    pub size: u64,
    /// Space used on disk in bytes.
    pub allocated: u64,
    pub atime: i64,
    pub mtime: i64,
    pub ctime: i64,
    /// Permission bits only, `0o7777`.
    pub mode: u32,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    /// Number of the mounted file system.
    pub dev: u32,
    pub kind: FileType,
    pub _pad: [u8; 3],
}

/// Header of one `READDIR` record. The name follows directly. The next record
/// starts `rec_len` bytes after this one, always a multiple of 8.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct DirentHeader {
    pub ino: u64,
    pub rec_len: u16,
    pub name_len: u16,
    pub kind: u8,
    pub _pad: [u8; 3],
}

#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct StatFs {
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub total_inodes: u64,
    pub free_inodes: u64,
    pub block_size: u32,
    /// Bit 0: read-only.
    pub flags: u32,
    /// For example "ext2", padded with zeros.
    pub fs_type: [u8; 16],
}

#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct MountArgs {
    /// Device path such as "/dev/usb0p2", or empty.
    pub source: super::process::Str,
    pub target: super::process::Str,
    /// "ext2", "fat", "tmpfs" or "bind".
    pub fs_type: super::process::Str,
    /// Bit 0: read-only.
    pub flags: u32,
    pub _pad: u32,
}

pub const POLLIN: u16 = 1;
pub const POLLOUT: u16 = 4;
pub const POLLERR: u16 = 8;
pub const POLLHUP: u16 = 16;
pub const POLLNVAL: u16 = 32;

#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct PollFd {
    pub fd: i32,
    pub events: u16,
    pub revents: u16,
}
