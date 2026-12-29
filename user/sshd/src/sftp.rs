//! SFTP protocol version 3 server (`draft-ietf-secsh-filexfer-02`) with OpenSSH
//! extensions (`posix-rename`, `statvfs`, `fstatvfs`, `fsync`, `hardlink` and
//! `limits`).
//!
//! Designed for both in-process protocol testing (via [`SftpSession::handle_packet`])
//! and standalone execution in `src/bin/sftp-server.rs` over non-blocking
//! standard input and standard output.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use fe_ulib::abi::fs::{FileType, NAME_MAX, Stat, StatFs};
use fe_ulib::io::{PipeReader, PipeWriter, Read, Seek, SeekFrom, Write};
use fe_ulib::poll::{self, OwnedFd, POLLERR, POLLHUP, POLLIN, POLLOUT, PollFd, RawFd};
use fe_ulib::prelude::*;
use fe_ulib::time::SystemTime;
use fe_ulib::{Errno, env, fs, path};
use fe_users::Database;
use fe_util::datetime::DateTime;

/// SFTP protocol version implemented by this server.
pub const SFTP_VERSION: u32 = 3;
/// Maximum allowed incoming or outgoing SFTP packet body length (256 KiB).
pub const MAX_PACKET_LEN: u32 = 256 * 1024;
/// Maximum bytes returned in one `SSH_FXP_READ` response.
pub const MAX_READ_LEN: u32 = 255 * 1024;
/// Maximum bytes accepted in one `SSH_FXP_WRITE` request.
pub const MAX_WRITE_LEN: u32 = 255 * 1024;
/// Maximum simultaneously open file and directory handles.
pub const MAX_OPEN_HANDLES: usize = 128;
/// Maximum directory entries returned per `SSH_FXP_READDIR` reply.
const READDIR_BATCH: usize = 64;
/// Soft cap on queued output bytes before pausing stdin reads for backpressure.
const MAX_QUEUED_OUTPUT: usize = 1024 * 1024;

// SFTP v3 packet types.
/// SFTP v3 constant `SSH_FXP_INIT`.
pub const SSH_FXP_INIT: u8 = 1;
/// SFTP v3 constant `SSH_FXP_VERSION`.
pub const SSH_FXP_VERSION: u8 = 2;
/// SFTP v3 constant `SSH_FXP_OPEN`.
pub const SSH_FXP_OPEN: u8 = 3;
/// SFTP v3 constant `SSH_FXP_CLOSE`.
pub const SSH_FXP_CLOSE: u8 = 4;
/// SFTP v3 constant `SSH_FXP_READ`.
pub const SSH_FXP_READ: u8 = 5;
/// SFTP v3 constant `SSH_FXP_WRITE`.
pub const SSH_FXP_WRITE: u8 = 6;
/// SFTP v3 constant `SSH_FXP_LSTAT`.
pub const SSH_FXP_LSTAT: u8 = 7;
/// SFTP v3 constant `SSH_FXP_FSTAT`.
pub const SSH_FXP_FSTAT: u8 = 8;
/// SFTP v3 constant `SSH_FXP_SETSTAT`.
pub const SSH_FXP_SETSTAT: u8 = 9;
/// SFTP v3 constant `SSH_FXP_FSETSTAT`.
pub const SSH_FXP_FSETSTAT: u8 = 10;
/// SFTP v3 constant `SSH_FXP_OPENDIR`.
pub const SSH_FXP_OPENDIR: u8 = 11;
/// SFTP v3 constant `SSH_FXP_READDIR`.
pub const SSH_FXP_READDIR: u8 = 12;
/// SFTP v3 constant `SSH_FXP_REMOVE`.
pub const SSH_FXP_REMOVE: u8 = 13;
/// SFTP v3 constant `SSH_FXP_MKDIR`.
pub const SSH_FXP_MKDIR: u8 = 14;
/// SFTP v3 constant `SSH_FXP_RMDIR`.
pub const SSH_FXP_RMDIR: u8 = 15;
/// SFTP v3 constant `SSH_FXP_REALPATH`.
pub const SSH_FXP_REALPATH: u8 = 16;
/// SFTP v3 constant `SSH_FXP_STAT`.
pub const SSH_FXP_STAT: u8 = 17;
/// SFTP v3 constant `SSH_FXP_RENAME`.
pub const SSH_FXP_RENAME: u8 = 18;
/// SFTP v3 constant `SSH_FXP_READLINK`.
pub const SSH_FXP_READLINK: u8 = 19;
/// SFTP v3 constant `SSH_FXP_SYMLINK`.
pub const SSH_FXP_SYMLINK: u8 = 20;
/// SFTP v3 constant `SSH_FXP_STATUS`.
pub const SSH_FXP_STATUS: u8 = 101;
/// SFTP v3 constant `SSH_FXP_HANDLE`.
pub const SSH_FXP_HANDLE: u8 = 102;
/// SFTP v3 constant `SSH_FXP_DATA`.
pub const SSH_FXP_DATA: u8 = 103;
/// SFTP v3 constant `SSH_FXP_NAME`.
pub const SSH_FXP_NAME: u8 = 104;
/// SFTP v3 constant `SSH_FXP_ATTRS`.
pub const SSH_FXP_ATTRS: u8 = 105;
/// SFTP v3 constant `SSH_FXP_EXTENDED`.
pub const SSH_FXP_EXTENDED: u8 = 200;
/// SFTP v3 constant `SSH_FXP_EXTENDED_REPLY`.
pub const SSH_FXP_EXTENDED_REPLY: u8 = 201;

// SFTP status codes.
/// SFTP v3 constant `SSH_FX_OK`.
pub const SSH_FX_OK: u32 = 0;
/// SFTP v3 constant `SSH_FX_EOF`.
pub const SSH_FX_EOF: u32 = 1;
/// SFTP v3 constant `SSH_FX_NO_SUCH_FILE`.
pub const SSH_FX_NO_SUCH_FILE: u32 = 2;
/// SFTP v3 constant `SSH_FX_PERMISSION_DENIED`.
pub const SSH_FX_PERMISSION_DENIED: u32 = 3;
/// SFTP v3 constant `SSH_FX_FAILURE`.
pub const SSH_FX_FAILURE: u32 = 4;
/// SFTP v3 constant `SSH_FX_BAD_MESSAGE`.
pub const SSH_FX_BAD_MESSAGE: u32 = 5;
/// SFTP v3 constant `SSH_FX_OP_UNSUPPORTED`.
pub const SSH_FX_OP_UNSUPPORTED: u32 = 8;

// Open flags (SSH_FXP_OPEN).
/// SFTP v3 constant `SSH_FXF_READ`.
pub const SSH_FXF_READ: u32 = 0x0000_0001;
/// SFTP v3 constant `SSH_FXF_WRITE`.
pub const SSH_FXF_WRITE: u32 = 0x0000_0002;
/// SFTP v3 constant `SSH_FXF_APPEND`.
pub const SSH_FXF_APPEND: u32 = 0x0000_0004;
/// SFTP v3 constant `SSH_FXF_CREAT`.
pub const SSH_FXF_CREAT: u32 = 0x0000_0008;
/// SFTP v3 constant `SSH_FXF_TRUNC`.
pub const SSH_FXF_TRUNC: u32 = 0x0000_0010;
/// SFTP v3 constant `SSH_FXF_EXCL`.
pub const SSH_FXF_EXCL: u32 = 0x0000_0020;

// Attribute bitflags.
/// SFTP v3 constant `SSH_FILEXFER_ATTR_SIZE`.
pub const SSH_FILEXFER_ATTR_SIZE: u32 = 0x0000_0001;
/// SFTP v3 constant `SSH_FILEXFER_ATTR_UIDGID`.
pub const SSH_FILEXFER_ATTR_UIDGID: u32 = 0x0000_0002;
/// SFTP v3 constant `SSH_FILEXFER_ATTR_PERMISSIONS`.
pub const SSH_FILEXFER_ATTR_PERMISSIONS: u32 = 0x0000_0004;
/// SFTP v3 constant `SSH_FILEXFER_ATTR_ACMODTIME`.
pub const SSH_FILEXFER_ATTR_ACMODTIME: u32 = 0x0000_0008;
/// SFTP v3 constant `SSH_FILEXFER_ATTR_EXTENDED`.
pub const SSH_FILEXFER_ATTR_EXTENDED: u32 = 0x8000_0000;

// OpenSSH statvfs flags.
const SSH_FXE_STATVFS_ST_RDONLY: u64 = 0x1;

// Extension names advertised in SSH_FXP_VERSION.
const EXT_POSIX_RENAME: &str = "posix-rename@openssh.com";
const EXT_STATVFS: &str = "statvfs@openssh.com";
const EXT_FSTATVFS: &str = "fstatvfs@openssh.com";
const EXT_FSYNC: &str = "fsync@openssh.com";
const EXT_HARDLINK: &str = "hardlink@openssh.com";
const EXT_LIMITS: &str = "limits@openssh.com";

/// Parsed SFTP file attributes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attrs {
    /// File size in bytes.
    pub size: Option<u64>,
    /// Owner user and group ids.
    pub uid_gid: Option<(u32, u32)>,
    /// POSIX file mode including type bits.
    pub permissions: Option<u32>,
    /// Access and modification timestamps in Unix seconds.
    pub acmodtime: Option<(u32, u32)>,
}

impl Attrs {
    /// Construct SFTP attributes from a Ferrite `Stat`.
    pub fn from_stat(stat: &Stat) -> Self {
        let type_bits: u32 = match stat.kind {
            FileType::File => 0o10_0000,
            FileType::Dir => 0o04_0000,
            FileType::CharDev => 0o02_0000,
            FileType::BlockDev => 0o06_0000,
            FileType::Pipe => 0o01_0000,
            FileType::Socket => 0o14_0000,
            FileType::Symlink => 0o12_0000,
        };
        let atime = (stat.atime / 1_000_000_000).clamp(0, u32::MAX as i64) as u32;
        let mtime = (stat.mtime / 1_000_000_000).clamp(0, u32::MAX as i64) as u32;
        Self {
            size: Some(stat.size),
            uid_gid: Some((stat.uid, stat.gid)),
            permissions: Some(type_bits | (stat.mode & 0o7777)),
            acmodtime: Some((atime, mtime)),
        }
    }

    fn encode(&self, out: &mut WireWriter) {
        let mut flags = 0u32;
        if self.size.is_some() {
            flags |= SSH_FILEXFER_ATTR_SIZE;
        }
        if self.uid_gid.is_some() {
            flags |= SSH_FILEXFER_ATTR_UIDGID;
        }
        if self.permissions.is_some() {
            flags |= SSH_FILEXFER_ATTR_PERMISSIONS;
        }
        if self.acmodtime.is_some() {
            flags |= SSH_FILEXFER_ATTR_ACMODTIME;
        }
        out.put_u32(flags);
        if let Some(size) = self.size {
            out.put_u64(size);
        }
        if let Some((uid, gid)) = self.uid_gid {
            out.put_u32(uid);
            out.put_u32(gid);
        }
        if let Some(perms) = self.permissions {
            out.put_u32(perms);
        }
        if let Some((atime, mtime)) = self.acmodtime {
            out.put_u32(atime);
            out.put_u32(mtime);
        }
    }

    fn decode(r: &mut WireReader<'_>) -> Option<Self> {
        let flags = r.u32()?;
        let size = if flags & SSH_FILEXFER_ATTR_SIZE != 0 {
            Some(r.u64()?)
        } else {
            None
        };
        let uid_gid = if flags & SSH_FILEXFER_ATTR_UIDGID != 0 {
            Some((r.u32()?, r.u32()?))
        } else {
            None
        };
        let permissions = if flags & SSH_FILEXFER_ATTR_PERMISSIONS != 0 {
            Some(r.u32()?)
        } else {
            None
        };
        let acmodtime = if flags & SSH_FILEXFER_ATTR_ACMODTIME != 0 {
            Some((r.u32()?, r.u32()?))
        } else {
            None
        };
        if flags & SSH_FILEXFER_ATTR_EXTENDED != 0 {
            let count = r.u32()?;
            if count > 256 {
                return None;
            }
            for _ in 0..count {
                let _k = r.bytes()?;
                let _v = r.bytes()?;
            }
        }
        Some(Self {
            size,
            uid_gid,
            permissions,
            acmodtime,
        })
    }
}

/// Big-endian SFTP wire reader.
pub struct WireReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> WireReader<'a> {
    /// Wrap a packet body slice.
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    /// Read one byte.
    pub fn u8(&mut self) -> Option<u8> {
        let b = *self.buf.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    /// Read a big-endian `u32`.
    pub fn u32(&mut self) -> Option<u32> {
        let end = self.pos.checked_add(4)?;
        let slice = self.buf.get(self.pos..end)?;
        self.pos = end;
        Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    /// Read a big-endian `u64`.
    pub fn u64(&mut self) -> Option<u64> {
        let end = self.pos.checked_add(8)?;
        let slice = self.buf.get(self.pos..end)?;
        self.pos = end;
        Some(u64::from_be_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    }

    /// Read a length-prefixed byte slice.
    pub fn bytes(&mut self) -> Option<&'a [u8]> {
        let len = self.u32()? as usize;
        let end = self.pos.checked_add(len)?;
        let slice = self.buf.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    /// Read a length-prefixed UTF-8 string.
    pub fn string(&mut self) -> Option<&'a str> {
        core::str::from_utf8(self.bytes()?).ok()
    }
}

/// Big-endian SFTP wire packet builder (includes 4-byte length prefix).
pub struct WireWriter {
    buf: Vec<u8>,
}

impl WireWriter {
    /// Start a new packet of `kind`.
    pub fn new(kind: u8) -> Self {
        let mut buf = Vec::with_capacity(64);
        buf.extend_from_slice(&[0, 0, 0, 0, kind]);
        Self { buf }
    }

    /// Start a packet with pre-allocated payload capacity.
    pub fn with_capacity(kind: u8, cap: usize) -> Self {
        let mut buf = Vec::with_capacity(cap.saturating_add(5));
        buf.extend_from_slice(&[0, 0, 0, 0, kind]);
        Self { buf }
    }

    /// Append a `u32`.
    pub fn put_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    /// Append a `u64`.
    pub fn put_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    /// Append a length-prefixed byte slice.
    pub fn put_bytes(&mut self, data: &[u8]) {
        self.put_u32(data.len() as u32);
        self.buf.extend_from_slice(data);
    }

    /// Append a length-prefixed string.
    pub fn put_str(&mut self, s: &str) {
        self.put_bytes(s.as_bytes());
    }

    /// Finalize the 4-byte length header and return the framed packet bytes.
    pub fn finish(mut self) -> Vec<u8> {
        let body_len = (self.buf.len() - 4) as u32;
        self.buf[..4].copy_from_slice(&body_len.to_be_bytes());
        self.buf
    }
}

struct OpenFile {
    file: fs::File,
    /// Canonicalized path at open time for path-based metadata and statfs operations.
    path: String,
    dev: u32,
    ino: u64,
    readable: bool,
    writable: bool,
    append: bool,
}

impl OpenFile {
    /// Confirm the stored path still resolves (without following a symlink) to
    /// the exact `(dev, ino)` of the open file handle.
    fn verified_path(&self) -> Result<&str, Errno> {
        let meta = fs::symlink_metadata(&self.path)?;
        if meta.is_symlink() || meta.dev() != self.dev || meta.ino() != self.ino {
            return Err(Errno::EACCES);
        }
        Ok(&self.path)
    }
}

struct DirItem {
    name: String,
    stat: Stat,
}

struct OpenDir {
    path: String,
    dev: u32,
    ino: u64,
    iter: fs::ReadDir,
    pending_dots: VecDeque<DirItem>,
    done: bool,
}

impl OpenDir {
    fn verified_stat(&self) -> Result<Stat, Errno> {
        let meta = fs::symlink_metadata(&self.path)?;
        if meta.is_symlink() || !meta.is_dir() || meta.dev() != self.dev || meta.ino() != self.ino {
            return Err(Errno::EACCES);
        }
        Ok(*meta.stat())
    }
}

enum Handle {
    File(OpenFile),
    Dir(OpenDir),
}

/// Stateful SFTP version 3 protocol session.
pub struct SftpSession {
    cwd: String,
    initialized: bool,
    next_handle: u64,
    handles: BTreeMap<u64, Handle>,
    users_cache: BTreeMap<u32, String>,
    groups_cache: BTreeMap<u32, String>,
}

impl SftpSession {
    /// Create a new SFTP session rooted at working directory `cwd`.
    pub fn new(cwd: String) -> Self {
        let db = Database::system();
        let mut users_cache = BTreeMap::new();
        let mut groups_cache = BTreeMap::new();
        if let Ok(users) = db.users() {
            for u in users {
                users_cache.insert(u.uid, u.name);
            }
        }
        if let Ok(groups) = db.groups() {
            for g in groups {
                groups_cache.insert(g.gid, g.name);
            }
        }
        Self {
            cwd,
            initialized: false,
            next_handle: 1,
            handles: BTreeMap::new(),
            users_cache,
            groups_cache,
        }
    }

    /// Number of currently open handles.
    pub fn open_handles(&self) -> usize {
        self.handles.len()
    }

    /// Process one complete SFTP packet body (type byte + payload) and return
    /// the framed reply packet (`[u32 len][u8 type][payload]`).
    ///
    /// Returns `None` only if the packet is fatally malformed before `INIT`.
    pub fn handle_packet(&mut self, body: &[u8]) -> Option<Vec<u8>> {
        let mut r = WireReader::new(body);
        let kind = r.u8()?;

        if !self.initialized {
            if kind != SSH_FXP_INIT {
                return None;
            }
            let _client_version = r.u32()?;
            self.initialized = true;
            return Some(build_version_packet());
        }

        let id = r.u32()?;
        let reply = match kind {
            SSH_FXP_OPEN => self.op_open(id, &mut r),
            SSH_FXP_CLOSE => self.op_close(id, &mut r),
            SSH_FXP_READ => self.op_read(id, &mut r),
            SSH_FXP_WRITE => self.op_write(id, &mut r),
            SSH_FXP_LSTAT => self.op_stat(id, &mut r, false),
            SSH_FXP_FSTAT => self.op_fstat(id, &mut r),
            SSH_FXP_SETSTAT => self.op_setstat(id, &mut r),
            SSH_FXP_FSETSTAT => self.op_fsetstat(id, &mut r),
            SSH_FXP_OPENDIR => self.op_opendir(id, &mut r),
            SSH_FXP_READDIR => self.op_readdir(id, &mut r),
            SSH_FXP_REMOVE => self.op_remove(id, &mut r),
            SSH_FXP_MKDIR => self.op_mkdir(id, &mut r),
            SSH_FXP_RMDIR => self.op_rmdir(id, &mut r),
            SSH_FXP_REALPATH => self.op_realpath(id, &mut r),
            SSH_FXP_STAT => self.op_stat(id, &mut r, true),
            SSH_FXP_RENAME => self.op_rename(id, &mut r, false),
            SSH_FXP_READLINK => self.op_readlink(id, &mut r),
            SSH_FXP_SYMLINK => self.op_symlink(id, &mut r),
            SSH_FXP_EXTENDED => self.op_extended(id, &mut r),
            _ => status_packet(id, SSH_FX_OP_UNSUPPORTED, "Unsupported operation"),
        };
        Some(reply)
    }

    fn alloc_handle(&mut self, handle: Handle) -> Result<u64, Errno> {
        if self.handles.len() >= MAX_OPEN_HANDLES {
            return Err(Errno::EMFILE);
        }
        let id = self.next_handle;
        self.next_handle = self.next_handle.wrapping_add(1).max(1);
        self.handles.insert(id, handle);
        Ok(id)
    }

    fn resolve_path(&self, raw: &str) -> Result<String, Errno> {
        if raw.is_empty() || raw.contains('\0') {
            return Err(Errno::EINVAL);
        }
        let joined = if path::is_absolute(raw) {
            raw.to_string()
        } else {
            path::join(&self.cwd, raw)
        };
        Ok(joined)
    }

    /// Resolve intermediate path components and symlinks on disk before
    /// collapsing `..`, returning a canonical target path whose parent exists.
    fn canonical_target_path(&self, raw: &str, follow_last: bool) -> Result<String, Errno> {
        const MAX_SYMLINKS: usize = 40;
        let joined = self.resolve_path(raw)?;
        let full = if path::is_absolute(&joined) {
            joined
        } else {
            path::join(&env::current_dir()?, &joined)
        };
        let trailing_slash = full.len() > 1 && full.ends_with('/');
        let mut todo: VecDeque<String> = full
            .split('/')
            .filter(|c| !c.is_empty())
            .map(String::from)
            .collect();
        let mut done = String::from("/");
        let mut links = 0usize;

        while let Some(name) = todo.pop_front() {
            match name.as_str() {
                "" | "." => {}
                ".." => {
                    // `done` has already resolved all symlinks, so parent is exact.
                    done = path::parent(&done).unwrap_or("/").to_string();
                }
                _ => {
                    let next = path::join(&done, &name);
                    let is_last = todo.is_empty() && !trailing_slash;
                    match fs::symlink_metadata(&next) {
                        Ok(meta) if meta.is_symlink() => {
                            if is_last && !follow_last {
                                return Ok(next);
                            }
                            links += 1;
                            if links > MAX_SYMLINKS {
                                return Err(Errno::ELOOP);
                            }
                            let target = fs::read_link(&next)?;
                            if path::is_absolute(&target) {
                                done = String::from("/");
                            }
                            for part in target.split('/').filter(|c| !c.is_empty()).rev() {
                                todo.push_front(part.to_string());
                            }
                        }
                        Ok(meta) => {
                            if (!todo.is_empty() || trailing_slash) && !meta.is_dir() {
                                return Err(Errno::ENOTDIR);
                            }
                            done = next;
                        }
                        Err(Errno::ENOENT) if is_last => {
                            return Ok(next);
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
        }
        Ok(done)
    }

    fn op_open(&mut self, id: u32, r: &mut WireReader<'_>) -> Vec<u8> {
        let (Some(raw_path), Some(pflags), Some(attrs)) = (r.string(), r.u32(), Attrs::decode(r))
        else {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed OPEN request");
        };
        let read = pflags & SSH_FXF_READ != 0;
        let write = pflags & SSH_FXF_WRITE != 0;
        let append = pflags & SSH_FXF_APPEND != 0;
        let creat = pflags & SSH_FXF_CREAT != 0;
        let trunc = pflags & SSH_FXF_TRUNC != 0;
        let excl = pflags & SSH_FXF_EXCL != 0;

        if !read && !write && !append {
            return status_packet(id, SSH_FX_FAILURE, "No open mode requested");
        }

        let target_path = match self.canonical_target_path(raw_path, !(creat && excl)) {
            Ok(p) => p,
            Err(e) => return errno_status(id, e),
        };

        let mut opts = fs::OpenOptions::new();
        opts.read(read);
        opts.write(write || append);
        // Avoid fe-ulib's EINVAL when both APPEND and TRUNC are set without EXCL;
        // append semantics are still honored on every write via `OpenFile.append`.
        if append && !trunc {
            opts.append(true);
        }
        if creat && excl {
            opts.create_new(true);
        } else if creat {
            opts.create(true);
        }
        if trunc && !(creat && excl) {
            opts.truncate(true);
        }
        let mode = attrs.permissions.map_or(0o666, |p| p & 0o0777);
        opts.mode(mode);

        let existed = fs::symlink_metadata(&target_path).is_ok();
        let file = match opts.open(&target_path) {
            Ok(f) => f,
            Err(e) => return errno_status(id, e),
        };
        let meta = match file.metadata() {
            Ok(m) => m,
            Err(e) => return errno_status(id, e),
        };
        if meta.is_dir() {
            return status_packet(id, SSH_FX_FAILURE, "Cannot open directory as file");
        }

        // Canonicalize the actual opened target so subsequent FSETSTAT / fstatvfs
        // operate on the real file and verify (dev, ino).
        let stored_path = fs::canonicalize(&target_path).unwrap_or(target_path);
        let open_file = OpenFile {
            file,
            path: stored_path,
            dev: meta.dev(),
            ino: meta.ino(),
            readable: read,
            writable: write || append,
            append,
        };
        if !existed
            && let Some(perms) = attrs.permissions
            && let Ok(verified) = open_file.verified_path()
        {
            let _ = fs::set_permissions(verified, fs::Permissions::from_mode(perms & 0o0777));
        }
        match self.alloc_handle(Handle::File(open_file)) {
            Ok(h) => handle_packet(id, h),
            Err(e) => errno_status(id, e),
        }
    }

    fn op_close(&mut self, id: u32, r: &mut WireReader<'_>) -> Vec<u8> {
        let Some(hid) = parse_handle_id(r) else {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed CLOSE request");
        };
        if self.handles.remove(&hid).is_some() {
            status_packet(id, SSH_FX_OK, "OK")
        } else {
            status_packet(id, SSH_FX_FAILURE, "Invalid handle")
        }
    }

    fn op_read(&mut self, id: u32, r: &mut WireReader<'_>) -> Vec<u8> {
        let (Some(hid), Some(offset), Some(len)) = (parse_handle_id(r), r.u64(), r.u32()) else {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed READ request");
        };
        let Some(Handle::File(of)) = self.handles.get(&hid) else {
            return status_packet(id, SSH_FX_FAILURE, "Invalid file handle");
        };
        if !of.readable {
            return status_packet(id, SSH_FX_PERMISSION_DENIED, "File not opened for reading");
        }
        let want = (len.min(MAX_READ_LEN)) as usize;
        if want == 0 {
            let mut w = WireWriter::with_capacity(SSH_FXP_DATA, 8);
            w.put_u32(id);
            w.put_bytes(&[]);
            return w.finish();
        }
        let mut buf = alloc::vec![0u8; want];
        match of.file.read_at(&mut buf, offset) {
            Ok(0) => status_packet(id, SSH_FX_EOF, "End of file"),
            Ok(n) => {
                let mut w = WireWriter::with_capacity(SSH_FXP_DATA, n + 8);
                w.put_u32(id);
                w.put_bytes(&buf[..n]);
                w.finish()
            }
            Err(e) => errno_status(id, e),
        }
    }

    fn op_write(&mut self, id: u32, r: &mut WireReader<'_>) -> Vec<u8> {
        let (Some(hid), Some(offset), Some(data)) = (parse_handle_id(r), r.u64(), r.bytes()) else {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed WRITE request");
        };
        if data.len() > MAX_WRITE_LEN as usize {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Write payload too large");
        }
        let Some(Handle::File(of)) = self.handles.get_mut(&hid) else {
            return status_packet(id, SSH_FX_FAILURE, "Invalid file handle");
        };
        if !of.writable {
            return status_packet(id, SSH_FX_PERMISSION_DENIED, "File not opened for writing");
        }

        if of.append {
            if let Err(e) = of.file.seek(SeekFrom::End(0)) {
                return errno_status(id, e);
            }
            if let Err(e) = of.file.write_all(data) {
                return errno_status(id, e);
            }
            return status_packet(id, SSH_FX_OK, "OK");
        }

        let mut written = 0usize;
        while written < data.len() {
            let pos = match offset.checked_add(written as u64) {
                Some(p) => p,
                None => return errno_status(id, Errno::EFBIG),
            };
            match of.file.write_at(&data[written..], pos) {
                Ok(0) => return errno_status(id, Errno::EIO),
                Ok(n) => written += n,
                Err(Errno::EINTR) => {}
                Err(e) => return errno_status(id, e),
            }
        }
        status_packet(id, SSH_FX_OK, "OK")
    }

    fn op_stat(&mut self, id: u32, r: &mut WireReader<'_>, follow: bool) -> Vec<u8> {
        let Some(raw) = r.string() else {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed STAT request");
        };
        let resolved = match self.resolve_path(raw) {
            Ok(p) => p,
            Err(e) => return errno_status(id, e),
        };
        let meta = if follow {
            fs::metadata(&resolved)
        } else {
            fs::symlink_metadata(&resolved)
        };
        match meta {
            Ok(m) => attrs_packet(id, &Attrs::from_stat(m.stat())),
            Err(e) => errno_status(id, e),
        }
    }

    fn op_fstat(&mut self, id: u32, r: &mut WireReader<'_>) -> Vec<u8> {
        let Some(hid) = parse_handle_id(r) else {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed FSTAT request");
        };
        match self.handles.get(&hid) {
            Some(Handle::File(of)) => match of.file.metadata() {
                Ok(m) => attrs_packet(id, &Attrs::from_stat(m.stat())),
                Err(e) => errno_status(id, e),
            },
            Some(Handle::Dir(dir)) => match dir.verified_stat() {
                Ok(stat) => attrs_packet(id, &Attrs::from_stat(&stat)),
                Err(e) => errno_status(id, e),
            },
            None => status_packet(id, SSH_FX_FAILURE, "Invalid handle"),
        }
    }

    fn op_setstat(&mut self, id: u32, r: &mut WireReader<'_>) -> Vec<u8> {
        let (Some(raw), Some(attrs)) = (r.string(), Attrs::decode(r)) else {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed SETSTAT request");
        };
        let resolved = match self.resolve_path(raw) {
            Ok(p) => p,
            Err(e) => return errno_status(id, e),
        };
        if let Err(e) = apply_attrs_to_path(&resolved, &attrs) {
            return errno_status(id, e);
        }
        status_packet(id, SSH_FX_OK, "OK")
    }

    fn op_fsetstat(&mut self, id: u32, r: &mut WireReader<'_>) -> Vec<u8> {
        let (Some(hid), Some(attrs)) = (parse_handle_id(r), Attrs::decode(r)) else {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed FSETSTAT request");
        };
        let Some(Handle::File(of)) = self.handles.get(&hid) else {
            return status_packet(id, SSH_FX_FAILURE, "Invalid file handle");
        };
        let needs_path =
            attrs.permissions.is_some() || attrs.uid_gid.is_some() || attrs.acmodtime.is_some();
        let verified = if needs_path {
            match of.verified_path() {
                Ok(p) => Some(p.to_string()),
                Err(e) => return errno_status(id, e),
            }
        } else {
            None
        };
        if let Some(size) = attrs.size
            && let Err(e) = of.file.set_len(size)
        {
            return errno_status(id, e);
        }
        if let Some(verified) = verified {
            let path_attrs = Attrs {
                size: None,
                ..attrs
            };
            if let Err(e) = apply_attrs_to_path(&verified, &path_attrs) {
                return errno_status(id, e);
            }
        }
        status_packet(id, SSH_FX_OK, "OK")
    }

    fn op_opendir(&mut self, id: u32, r: &mut WireReader<'_>) -> Vec<u8> {
        let Some(raw) = r.string() else {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed OPENDIR request");
        };
        let resolved = match self.resolve_path(raw) {
            Ok(p) => p,
            Err(e) => return errno_status(id, e),
        };
        let canon = fs::canonicalize(&resolved).unwrap_or(resolved);
        let dot = match fs::symlink_metadata(&canon) {
            Ok(m) => m,
            Err(e) => return errno_status(id, e),
        };
        let iter = match fs::read_dir(&canon) {
            Ok(rd) => rd,
            Err(e) => return errno_status(id, e),
        };

        let mut pending_dots = VecDeque::with_capacity(2);
        pending_dots.push_back(DirItem {
            name: String::from("."),
            stat: *dot.stat(),
        });
        let parent_path = path::join(&canon, "..");
        if let Ok(dotdot) = fs::metadata(&parent_path) {
            pending_dots.push_back(DirItem {
                name: String::from(".."),
                stat: *dotdot.stat(),
            });
        }

        let open_dir = OpenDir {
            path: canon,
            dev: dot.dev(),
            ino: dot.ino(),
            iter,
            pending_dots,
            done: false,
        };
        match self.alloc_handle(Handle::Dir(open_dir)) {
            Ok(h) => handle_packet(id, h),
            Err(e) => errno_status(id, e),
        }
    }

    fn op_readdir(&mut self, id: u32, r: &mut WireReader<'_>) -> Vec<u8> {
        let Some(hid) = parse_handle_id(r) else {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed READDIR request");
        };
        let now_secs = SystemTime::now().unix_nanos() / 1_000_000_000;
        let Some(Handle::Dir(dir)) = self.handles.get_mut(&hid) else {
            return status_packet(id, SSH_FX_FAILURE, "Invalid directory handle");
        };
        if dir.done {
            return status_packet(id, SSH_FX_EOF, "End of directory");
        }

        let mut batch: Vec<DirItem> = Vec::with_capacity(READDIR_BATCH);
        while batch.len() < READDIR_BATCH {
            if let Some(dot) = dir.pending_dots.pop_front() {
                batch.push(dot);
                continue;
            }
            match dir.iter.next() {
                Some(Ok(entry)) => {
                    let name = entry.file_name();
                    if name == "." || name == ".." {
                        continue;
                    }
                    let full = path::join(&dir.path, &name);
                    if let Ok(meta) = fs::symlink_metadata(&full) {
                        batch.push(DirItem {
                            name,
                            stat: *meta.stat(),
                        });
                    }
                }
                Some(Err(_)) => continue,
                None => {
                    dir.done = true;
                    break;
                }
            }
        }

        if batch.is_empty() {
            dir.done = true;
            return status_packet(id, SSH_FX_EOF, "End of directory");
        }

        let mut w = WireWriter::with_capacity(SSH_FXP_NAME, batch.len() * 128 + 16);
        w.put_u32(id);
        w.put_u32(batch.len() as u32);
        for item in &batch {
            let owner = self.users_cache.get(&item.stat.uid).map(String::as_str);
            let group = self.groups_cache.get(&item.stat.gid).map(String::as_str);
            let longname = format_longname(&item.name, &item.stat, owner, group, now_secs);
            w.put_str(&item.name);
            w.put_str(&longname);
            Attrs::from_stat(&item.stat).encode(&mut w);
        }
        w.finish()
    }

    fn op_remove(&mut self, id: u32, r: &mut WireReader<'_>) -> Vec<u8> {
        let Some(raw) = r.string() else {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed REMOVE request");
        };
        let resolved = match self.resolve_path(raw) {
            Ok(p) => p,
            Err(e) => return errno_status(id, e),
        };
        match fs::remove_file(&resolved) {
            Ok(()) => status_packet(id, SSH_FX_OK, "OK"),
            Err(e) => errno_status(id, e),
        }
    }

    fn op_mkdir(&mut self, id: u32, r: &mut WireReader<'_>) -> Vec<u8> {
        let (Some(raw), Some(attrs)) = (r.string(), Attrs::decode(r)) else {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed MKDIR request");
        };
        let resolved = match self.resolve_path(raw) {
            Ok(p) => p,
            Err(e) => return errno_status(id, e),
        };
        if let Err(e) = fs::create_dir(&resolved) {
            return errno_status(id, e);
        }
        if let Some(perms) = attrs.permissions {
            let _ = fs::set_permissions(&resolved, fs::Permissions::from_mode(perms & 0o7777));
        }
        status_packet(id, SSH_FX_OK, "OK")
    }

    fn op_rmdir(&mut self, id: u32, r: &mut WireReader<'_>) -> Vec<u8> {
        let Some(raw) = r.string() else {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed RMDIR request");
        };
        let resolved = match self.resolve_path(raw) {
            Ok(p) => p,
            Err(e) => return errno_status(id, e),
        };
        match fs::remove_dir(&resolved) {
            Ok(()) => status_packet(id, SSH_FX_OK, "OK"),
            Err(e) => errno_status(id, e),
        }
    }

    fn op_realpath(&mut self, id: u32, r: &mut WireReader<'_>) -> Vec<u8> {
        let Some(raw) = r.string() else {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed REALPATH request");
        };
        let query = if raw.is_empty() { "." } else { raw };
        let resolved = match self.resolve_path(query) {
            Ok(p) => p,
            Err(e) => return errno_status(id, e),
        };
        match fs::canonicalize(&resolved) {
            Ok(canon) => {
                let mut w = WireWriter::with_capacity(SSH_FXP_NAME, canon.len() * 2 + 32);
                w.put_u32(id);
                w.put_u32(1);
                w.put_str(&canon);
                w.put_str(&canon);
                Attrs::default().encode(&mut w);
                w.finish()
            }
            Err(e) => errno_status(id, e),
        }
    }

    fn op_rename(&mut self, id: u32, r: &mut WireReader<'_>, posix: bool) -> Vec<u8> {
        let (Some(old_raw), Some(new_raw)) = (r.string(), r.string()) else {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed RENAME request");
        };
        let (Ok(old_path), Ok(new_path)) = (self.resolve_path(old_raw), self.resolve_path(new_raw))
        else {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Invalid path");
        };
        if !posix && fs::symlink_metadata(&new_path).is_ok() {
            return status_packet(id, SSH_FX_FAILURE, "Target already exists");
        }
        match fs::rename(&old_path, &new_path) {
            Ok(()) => status_packet(id, SSH_FX_OK, "OK"),
            Err(e) => errno_status(id, e),
        }
    }

    fn op_readlink(&mut self, id: u32, r: &mut WireReader<'_>) -> Vec<u8> {
        let Some(raw) = r.string() else {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed READLINK request");
        };
        let resolved = match self.resolve_path(raw) {
            Ok(p) => p,
            Err(e) => return errno_status(id, e),
        };
        match fs::read_link(&resolved) {
            Ok(target) => {
                let mut w = WireWriter::with_capacity(SSH_FXP_NAME, target.len() * 2 + 32);
                w.put_u32(id);
                w.put_u32(1);
                w.put_str(&target);
                w.put_str(&target);
                Attrs::default().encode(&mut w);
                w.finish()
            }
            Err(e) => errno_status(id, e),
        }
    }

    fn op_symlink(&mut self, id: u32, r: &mut WireReader<'_>) -> Vec<u8> {
        // OpenSSH sftp-server and clients use (targetpath, linkpath) order.
        let (Some(target), Some(link_raw)) = (r.string(), r.string()) else {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed SYMLINK request");
        };
        if target.is_empty() || target.contains('\0') {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Invalid symlink target");
        }
        let link_path = match self.resolve_path(link_raw) {
            Ok(p) => p,
            Err(e) => return errno_status(id, e),
        };
        match fs::symlink(target, &link_path) {
            Ok(()) => status_packet(id, SSH_FX_OK, "OK"),
            Err(e) => errno_status(id, e),
        }
    }

    fn op_extended(&mut self, id: u32, r: &mut WireReader<'_>) -> Vec<u8> {
        let Some(name) = r.string() else {
            return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed EXTENDED request");
        };
        match name {
            EXT_POSIX_RENAME => self.op_rename(id, r, true),
            EXT_STATVFS => {
                let Some(raw) = r.string() else {
                    return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed statvfs request");
                };
                let resolved = match self.resolve_path(raw) {
                    Ok(p) => p,
                    Err(e) => return errno_status(id, e),
                };
                match fs::statfs(&resolved) {
                    Ok(sf) => statvfs_reply(id, &sf),
                    Err(e) => errno_status(id, e),
                }
            }
            EXT_FSTATVFS => {
                let Some(hid) = parse_handle_id(r) else {
                    return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed fstatvfs request");
                };
                let Some(Handle::File(of)) = self.handles.get(&hid) else {
                    return status_packet(id, SSH_FX_FAILURE, "Invalid file handle");
                };
                let verified = match of.verified_path() {
                    Ok(p) => p,
                    Err(e) => return errno_status(id, e),
                };
                match fs::statfs(verified) {
                    Ok(sf) => statvfs_reply(id, &sf),
                    Err(e) => errno_status(id, e),
                }
            }
            EXT_FSYNC => {
                let Some(hid) = parse_handle_id(r) else {
                    return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed fsync request");
                };
                let Some(Handle::File(of)) = self.handles.get(&hid) else {
                    return status_packet(id, SSH_FX_FAILURE, "Invalid file handle");
                };
                match of.file.sync_all() {
                    Ok(()) => status_packet(id, SSH_FX_OK, "OK"),
                    Err(e) => errno_status(id, e),
                }
            }
            EXT_HARDLINK => {
                let (Some(old_raw), Some(new_raw)) = (r.string(), r.string()) else {
                    return status_packet(id, SSH_FX_BAD_MESSAGE, "Malformed hardlink request");
                };
                let (Ok(old_path), Ok(new_path)) =
                    (self.resolve_path(old_raw), self.resolve_path(new_raw))
                else {
                    return status_packet(id, SSH_FX_BAD_MESSAGE, "Invalid path");
                };
                match fs::hard_link(&old_path, &new_path) {
                    Ok(()) => status_packet(id, SSH_FX_OK, "OK"),
                    Err(e) => errno_status(id, e),
                }
            }
            EXT_LIMITS => {
                let mut w = WireWriter::with_capacity(SSH_FXP_EXTENDED_REPLY, 40);
                w.put_u32(id);
                w.put_u64(u64::from(MAX_PACKET_LEN));
                w.put_u64(u64::from(MAX_READ_LEN));
                w.put_u64(u64::from(MAX_WRITE_LEN));
                w.put_u64(MAX_OPEN_HANDLES as u64);
                w.finish()
            }
            _ => status_packet(id, SSH_FX_OP_UNSUPPORTED, "Unsupported extension"),
        }
    }
}

fn build_version_packet() -> Vec<u8> {
    let mut w = WireWriter::with_capacity(SSH_FXP_VERSION, 256);
    w.put_u32(SFTP_VERSION);
    for (name, ver) in [
        (EXT_POSIX_RENAME, "1"),
        (EXT_STATVFS, "2"),
        (EXT_FSTATVFS, "2"),
        (EXT_FSYNC, "1"),
        (EXT_HARDLINK, "1"),
        (EXT_LIMITS, "1"),
    ] {
        w.put_str(name);
        w.put_str(ver);
    }
    w.finish()
}

fn parse_handle_id(r: &mut WireReader<'_>) -> Option<u64> {
    let bytes = r.bytes()?;
    let arr: [u8; 8] = bytes.try_into().ok()?;
    Some(u64::from_be_bytes(arr))
}

fn handle_packet(id: u32, handle: u64) -> Vec<u8> {
    let mut w = WireWriter::with_capacity(SSH_FXP_HANDLE, 20);
    w.put_u32(id);
    w.put_bytes(&handle.to_be_bytes());
    w.finish()
}

fn attrs_packet(id: u32, attrs: &Attrs) -> Vec<u8> {
    let mut w = WireWriter::with_capacity(SSH_FXP_ATTRS, 48);
    w.put_u32(id);
    attrs.encode(&mut w);
    w.finish()
}

fn statvfs_reply(id: u32, sf: &StatFs) -> Vec<u8> {
    let bsize = u64::from(sf.block_size.max(1));
    let blocks = sf.total_bytes / bsize;
    let bfree = sf.free_bytes / bsize;
    let flag = if sf.flags & 1 != 0 {
        SSH_FXE_STATVFS_ST_RDONLY
    } else {
        0
    };
    let mut w = WireWriter::with_capacity(SSH_FXP_EXTENDED_REPLY, 96);
    w.put_u32(id);
    w.put_u64(bsize);
    w.put_u64(bsize);
    w.put_u64(blocks);
    w.put_u64(bfree);
    w.put_u64(bfree);
    w.put_u64(sf.total_inodes);
    w.put_u64(sf.free_inodes);
    w.put_u64(sf.free_inodes);
    w.put_u64(0);
    w.put_u64(flag);
    w.put_u64(NAME_MAX as u64);
    w.finish()
}

/// Build an `SSH_FXP_STATUS` reply packet.
pub fn status_packet(id: u32, code: u32, message: &str) -> Vec<u8> {
    let mut w = WireWriter::with_capacity(SSH_FXP_STATUS, message.len() + 24);
    w.put_u32(id);
    w.put_u32(code);
    w.put_str(message);
    w.put_str("");
    w.finish()
}

fn errno_status(id: u32, err: Errno) -> Vec<u8> {
    let code = match err {
        Errno::ENOENT => SSH_FX_NO_SUCH_FILE,
        Errno::EACCES | Errno::EPERM => SSH_FX_PERMISSION_DENIED,
        Errno::EOPNOTSUPP | Errno::ENOSYS => SSH_FX_OP_UNSUPPORTED,
        _ => SSH_FX_FAILURE,
    };
    status_packet(id, code, &format!("{err}"))
}

fn apply_attrs_to_path(target: &str, attrs: &Attrs) -> Result<(), Errno> {
    if let Some(size) = attrs.size {
        let f = fs::OpenOptions::new().write(true).open(target)?;
        f.set_len(size)?;
    }
    if let Some(perms) = attrs.permissions {
        fs::set_permissions(target, fs::Permissions::from_mode(perms & 0o7777))?;
    }
    if let Some((uid, gid)) = attrs.uid_gid {
        fs::chown(target, Some(uid), Some(gid))?;
    }
    if let Some((atime, mtime)) = attrs.acmodtime {
        let a = SystemTime::from_unix_nanos(i64::from(atime) * 1_000_000_000);
        let m = SystemTime::from_unix_nanos(i64::from(mtime) * 1_000_000_000);
        fs::set_times(target, Some(a), Some(m))?;
    }
    Ok(())
}

/// Format an `ls -l` style SFTP `longname` entry.
pub fn format_longname(
    name: &str,
    stat: &Stat,
    owner: Option<&str>,
    group: Option<&str>,
    now_secs: i64,
) -> String {
    let m = stat.mode;
    let mut mode_str = String::with_capacity(10);
    mode_str.push(stat.kind.letter());
    mode_str.push(if m & 0o400 != 0 { 'r' } else { '-' });
    mode_str.push(if m & 0o200 != 0 { 'w' } else { '-' });
    mode_str.push(match (m & 0o100 != 0, m & 0o4000 != 0) {
        (true, true) => 's',
        (false, true) => 'S',
        (true, false) => 'x',
        (false, false) => '-',
    });
    mode_str.push(if m & 0o040 != 0 { 'r' } else { '-' });
    mode_str.push(if m & 0o020 != 0 { 'w' } else { '-' });
    mode_str.push(match (m & 0o010 != 0, m & 0o2000 != 0) {
        (true, true) => 's',
        (false, true) => 'S',
        (true, false) => 'x',
        (false, false) => '-',
    });
    mode_str.push(if m & 0o004 != 0 { 'r' } else { '-' });
    mode_str.push(if m & 0o002 != 0 { 'w' } else { '-' });
    mode_str.push(match (m & 0o001 != 0, m & 0o1000 != 0) {
        (true, true) => 't',
        (false, true) => 'T',
        (true, false) => 'x',
        (false, false) => '-',
    });

    let uid_str;
    let user_col = match owner {
        Some(u) => u,
        None => {
            uid_str = format!("{}", stat.uid);
            &uid_str
        }
    };
    let gid_str;
    let group_col = match group {
        Some(g) => g,
        None => {
            gid_str = format!("{}", stat.gid);
            &gid_str
        }
    };

    let mtime_secs = stat.mtime / 1_000_000_000;
    let dt = DateTime::from_unix_nanos(stat.mtime);
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = MONTHS
        .get(usize::from(dt.date.month().saturating_sub(1)))
        .copied()
        .unwrap_or("Jan");
    let six_months: i64 = 180 * 24 * 3600;
    let date_col = if now_secs.saturating_sub(mtime_secs).unsigned_abs() <= six_months as u64 {
        format!(
            "{month} {:2} {:02}:{:02}",
            dt.date.day(),
            dt.time.hour(),
            dt.time.minute()
        )
    } else {
        format!("{month} {:2}  {:04}", dt.date.day(), dt.date.year())
    };

    format!(
        "{mode_str} {:3} {:8} {:8} {:8} {date_col} {name}",
        stat.nlink.max(1),
        user_col,
        group_col,
        stat.size,
    )
}

/// Run the SFTP server over standard input (fd 0) and standard output (fd 1)
/// using a non-blocking poll loop that supports pipelined requests without
/// deadlocking or unbounded memory growth.
enum InputPacketState {
    Complete,
    Incomplete,
    Invalid,
}

fn inspect_input_packet(avail: &[u8]) -> InputPacketState {
    if avail.len() < 4 {
        return InputPacketState::Incomplete;
    }
    let pkt_len = u32::from_be_bytes([avail[0], avail[1], avail[2], avail[3]]);
    if pkt_len == 0 || pkt_len > MAX_PACKET_LEN {
        return InputPacketState::Invalid;
    }
    let total = 4usize.saturating_add(pkt_len as usize);
    if avail.len() >= total {
        InputPacketState::Complete
    } else {
        InputPacketState::Incomplete
    }
}

/// Runs the SFTP v3 subsystem server on standard input and output.
pub fn run_stdio() -> i32 {
    let cwd = env::current_dir().unwrap_or_else(|_| String::from("/"));
    // SAFETY: descriptors 0 and 1 are standard input/output and stay open for
    // the process lifetime; `run_fds` borrows them via `ManuallyDrop`.
    unsafe { run_fds(0, 1, cwd) }
}

/// Run the SFTP non-blocking poll loop over caller-owned raw descriptors
/// `in_fd` and `out_fd` without closing either descriptor on return.
///
/// # Safety
/// `in_fd` and `out_fd` must be valid, open file descriptors for the duration
/// of this call.
pub unsafe fn run_fds(in_fd: RawFd, out_fd: RawFd, cwd: String) -> i32 {
    let mut session = SftpSession::new(cwd);

    let _ = poll::set_nonblocking(&in_fd, true);
    let _ = poll::set_nonblocking(&out_fd, true);

    // Use unbuffered PipeReader/PipeWriter directly rather than `fe_ulib::io::stdin()`/
    // `stdout()`, which wrap stdio in internal buffers and block on EAGAIN.
    // `ManuallyDrop` ensures the caller retains ownership of both descriptors.
    // SAFETY: guaranteed by function contract.
    let mut raw_in =
        core::mem::ManuallyDrop::new(PipeReader::from(unsafe { OwnedFd::from_raw_fd(in_fd) }));
    // SAFETY: guaranteed by function contract.
    let mut raw_out =
        core::mem::ManuallyDrop::new(PipeWriter::from(unsafe { OwnedFd::from_raw_fd(out_fd) }));

    let mut in_buf: Vec<u8> = Vec::with_capacity(64 * 1024);
    let mut in_start: usize = 0;
    let mut out_queue: VecDeque<(Vec<u8>, usize)> = VecDeque::new();
    let mut queued_bytes: usize = 0;
    let mut stdin_eof = false;
    let mut read_chunk = alloc::vec![0u8; 64 * 1024];

    loop {
        // Parse and dispatch as many complete packets as fit under the output cap.
        while queued_bytes < MAX_QUEUED_OUTPUT {
            let avail = &in_buf[in_start..];
            if avail.len() < 4 {
                break;
            }
            let pkt_len = u32::from_be_bytes([avail[0], avail[1], avail[2], avail[3]]);
            if pkt_len == 0 || pkt_len > MAX_PACKET_LEN {
                return 1;
            }
            let total = 4usize.saturating_add(pkt_len as usize);
            if avail.len() < total {
                break;
            }
            let body = &avail[4..total];
            let reply = match session.handle_packet(body) {
                Some(r) => r,
                None => return 1,
            };
            in_start += total;
            queued_bytes += reply.len();
            out_queue.push_back((reply, 0));
        }

        if in_start > 0 && (in_start >= in_buf.len() / 2 || in_start == in_buf.len()) {
            in_buf.drain(..in_start);
            in_start = 0;
        }

        // Flush queued replies eagerly before polling to minimize roundtrip latency.
        while let Some((pkt, off)) = out_queue.front_mut() {
            match raw_out.write(&pkt[*off..]) {
                Ok(0) => return 0,
                Ok(n) => {
                    *off += n;
                    queued_bytes = queued_bytes.saturating_sub(n);
                    if *off >= pkt.len() {
                        out_queue.pop_front();
                    }
                }
                Err(Errno::EAGAIN | Errno::EINTR) => break,
                Err(_) => return 0,
            }
        }

        // Re-enter the parse loop whenever draining output freed space and a
        // complete packet is already buffered in `in_buf[in_start..]`.
        if queued_bytes < MAX_QUEUED_OUTPUT && in_start < in_buf.len() {
            match inspect_input_packet(&in_buf[in_start..]) {
                InputPacketState::Complete => continue,
                InputPacketState::Invalid => return 1,
                InputPacketState::Incomplete => {}
            }
        }

        if stdin_eof && out_queue.is_empty() {
            // No complete packet remains; trailing truncated bytes are a protocol error.
            return if in_start < in_buf.len() { 1 } else { 0 };
        }

        let mut fds = [
            PollFd {
                fd: in_fd,
                events: if !stdin_eof && queued_bytes < MAX_QUEUED_OUTPUT {
                    POLLIN
                } else {
                    0
                },
                revents: 0,
            },
            PollFd {
                fd: out_fd,
                events: if !out_queue.is_empty() { POLLOUT } else { 0 },
                revents: 0,
            },
        ];

        match poll::poll(&mut fds, None) {
            Ok(_) => {}
            Err(Errno::EINTR) => continue,
            Err(_) => return 1,
        }

        if fds[1].revents & (POLLERR | POLLHUP) != 0 {
            return 0;
        }
        if fds[1].revents & POLLOUT != 0 {
            while let Some((pkt, off)) = out_queue.front_mut() {
                match raw_out.write(&pkt[*off..]) {
                    Ok(0) => return 0,
                    Ok(n) => {
                        *off += n;
                        queued_bytes = queued_bytes.saturating_sub(n);
                        if *off >= pkt.len() {
                            out_queue.pop_front();
                        }
                    }
                    Err(Errno::EAGAIN | Errno::EINTR) => break,
                    Err(_) => return 0,
                }
            }
        }

        if fds[0].revents & (POLLIN | POLLHUP | POLLERR) != 0 && !stdin_eof {
            match raw_in.read(&mut read_chunk) {
                Ok(0) => stdin_eof = true,
                Ok(n) => {
                    in_buf.extend_from_slice(&read_chunk[..n]);
                }
                Err(Errno::EAGAIN | Errno::EINTR) => {}
                Err(_) => stdin_eof = true,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_req(kind: u8, build: impl FnOnce(&mut WireWriter)) -> Vec<u8> {
        let mut w = WireWriter::new(kind);
        build(&mut w);
        let framed = w.finish();
        framed[4..].to_vec()
    }

    fn parse_status(pkt: &[u8]) -> (u32, u32, String) {
        let mut r = WireReader::new(&pkt[4..]);
        assert_eq!(r.u8(), Some(SSH_FXP_STATUS));
        let id = r.u32().unwrap();
        let code = r.u32().unwrap();
        let msg = r.string().unwrap().to_string();
        (id, code, msg)
    }

    fn init_session(dir: &str) -> SftpSession {
        let mut sess = SftpSession::new(dir.to_string());
        let init = mk_req(SSH_FXP_INIT, |w| w.put_u32(3));
        let resp = sess.handle_packet(&init).expect("version reply");
        let mut r = WireReader::new(&resp[4..]);
        assert_eq!(r.u8(), Some(SSH_FXP_VERSION));
        assert_eq!(r.u32(), Some(3));
        let mut exts = Vec::new();
        while let (Some(k), Some(v)) = (r.string(), r.string()) {
            exts.push((k.to_string(), v.to_string()));
        }
        assert!(exts.iter().any(|(k, _)| k == EXT_POSIX_RENAME));
        assert!(exts.iter().any(|(k, _)| k == EXT_STATVFS));
        assert!(exts.iter().any(|(k, _)| k == EXT_FSTATVFS));
        assert!(exts.iter().any(|(k, _)| k == EXT_FSYNC));
        assert!(exts.iter().any(|(k, _)| k == EXT_HARDLINK));
        assert!(exts.iter().any(|(k, _)| k == EXT_LIMITS));
        sess
    }

    fn temp_dir(name: &str) -> String {
        let dir = format!("/tmp/ferrite-sftp-test-{}-{}", fe_ulib::process::id(), name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn open_write_read_fstat_fsetstat_fsync_fstatvfs_close_flow() {
        let dir = temp_dir("fileops");
        let mut sess = init_session(&dir);

        // OPEN for create + read + write.
        let open = mk_req(SSH_FXP_OPEN, |w| {
            w.put_u32(1);
            w.put_str("hello.txt");
            w.put_u32(SSH_FXF_READ | SSH_FXF_WRITE | SSH_FXF_CREAT | SSH_FXF_TRUNC);
            Attrs {
                permissions: Some(0o640),
                ..Attrs::default()
            }
            .encode(w);
        });
        let resp = sess.handle_packet(&open).unwrap();
        let mut r = WireReader::new(&resp[4..]);
        assert_eq!(r.u8(), Some(SSH_FXP_HANDLE));
        assert_eq!(r.u32(), Some(1));
        let handle = r.bytes().unwrap().to_vec();

        // WRITE at offset 0 and offset 6.
        let write1 = mk_req(SSH_FXP_WRITE, |w| {
            w.put_u32(2);
            w.put_bytes(&handle);
            w.put_u64(0);
            w.put_bytes(b"hello ");
        });
        assert_eq!(
            parse_status(&sess.handle_packet(&write1).unwrap()).1,
            SSH_FX_OK
        );
        let write2 = mk_req(SSH_FXP_WRITE, |w| {
            w.put_u32(3);
            w.put_bytes(&handle);
            w.put_u64(6);
            w.put_bytes(b"ferrite!");
        });
        assert_eq!(
            parse_status(&sess.handle_packet(&write2).unwrap()).1,
            SSH_FX_OK
        );

        // FSYNC extension.
        let fsync_req = mk_req(SSH_FXP_EXTENDED, |w| {
            w.put_u32(4);
            w.put_str(EXT_FSYNC);
            w.put_bytes(&handle);
        });
        assert_eq!(
            parse_status(&sess.handle_packet(&fsync_req).unwrap()).1,
            SSH_FX_OK
        );

        // READ back.
        let read_req = mk_req(SSH_FXP_READ, |w| {
            w.put_u32(5);
            w.put_bytes(&handle);
            w.put_u64(0);
            w.put_u32(64);
        });
        let rresp = sess.handle_packet(&read_req).unwrap();
        let mut rr = WireReader::new(&rresp[4..]);
        assert_eq!(rr.u8(), Some(SSH_FXP_DATA));
        assert_eq!(rr.u32(), Some(5));
        assert_eq!(rr.bytes().unwrap(), b"hello ferrite!");

        // READ at EOF.
        let eof_req = mk_req(SSH_FXP_READ, |w| {
            w.put_u32(6);
            w.put_bytes(&handle);
            w.put_u64(14);
            w.put_u32(64);
        });
        assert_eq!(
            parse_status(&sess.handle_packet(&eof_req).unwrap()).1,
            SSH_FX_EOF
        );

        // FSETSTAT: change size to 5 and mode to 0600.
        let fset = mk_req(SSH_FXP_FSETSTAT, |w| {
            w.put_u32(7);
            w.put_bytes(&handle);
            Attrs {
                size: Some(5),
                permissions: Some(0o600),
                acmodtime: Some((1_700_000_000, 1_700_000_123)),
                uid_gid: None,
            }
            .encode(w);
        });
        assert_eq!(
            parse_status(&sess.handle_packet(&fset).unwrap()).1,
            SSH_FX_OK
        );

        // FSTAT verifies size 5 and permissions.
        let fstat = mk_req(SSH_FXP_FSTAT, |w| {
            w.put_u32(8);
            w.put_bytes(&handle);
        });
        let fresp = sess.handle_packet(&fstat).unwrap();
        let mut fr = WireReader::new(&fresp[4..]);
        assert_eq!(fr.u8(), Some(SSH_FXP_ATTRS));
        assert_eq!(fr.u32(), Some(8));
        let attrs = Attrs::decode(&mut fr).unwrap();
        assert_eq!(attrs.size, Some(5));
        assert_eq!(attrs.permissions.unwrap() & 0o777, 0o600);
        assert_eq!(attrs.permissions.unwrap() & 0o17_0000, 0o10_0000);

        // FSTATVFS extension.
        let fv = mk_req(SSH_FXP_EXTENDED, |w| {
            w.put_u32(9);
            w.put_str(EXT_FSTATVFS);
            w.put_bytes(&handle);
        });
        let fv_resp = sess.handle_packet(&fv).unwrap();
        let mut fvr = WireReader::new(&fv_resp[4..]);
        assert_eq!(fvr.u8(), Some(SSH_FXP_EXTENDED_REPLY));
        assert_eq!(fvr.u32(), Some(9));
        let bsize = fvr.u64().unwrap();
        assert!(bsize > 0);

        // CLOSE.
        let close = mk_req(SSH_FXP_CLOSE, |w| {
            w.put_u32(10);
            w.put_bytes(&handle);
        });
        assert_eq!(
            parse_status(&sess.handle_packet(&close).unwrap()).1,
            SSH_FX_OK
        );
        assert_eq!(sess.open_handles(), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fsetstat_rejects_symlink_swap_toctou() {
        let dir = temp_dir("toctou");
        let mut sess = init_session(&dir);

        let victim = format!("{dir}/victim.txt");
        fs::write(&victim, b"secret").unwrap();
        fs::set_permissions(&victim, fs::Permissions::from_mode(0o600)).unwrap();

        let open = mk_req(SSH_FXP_OPEN, |w| {
            w.put_u32(1);
            w.put_str("target.txt");
            w.put_u32(SSH_FXF_WRITE | SSH_FXF_CREAT | SSH_FXF_TRUNC);
            Attrs::default().encode(w);
        });
        let resp = sess.handle_packet(&open).unwrap();
        let mut r = WireReader::new(&resp[4..]);
        assert_eq!(r.u8(), Some(SSH_FXP_HANDLE));
        let _ = r.u32();
        let handle = r.bytes().unwrap().to_vec();

        // Replace target.txt with a symlink to victim.txt while handle stays open.
        let target = format!("{dir}/target.txt");
        fs::remove_file(&target).unwrap();
        fs::symlink(&victim, &target).unwrap();

        let fset = mk_req(SSH_FXP_FSETSTAT, |w| {
            w.put_u32(2);
            w.put_bytes(&handle);
            Attrs {
                permissions: Some(0o666),
                ..Attrs::default()
            }
            .encode(w);
        });
        assert_eq!(
            parse_status(&sess.handle_packet(&fset).unwrap()).1,
            SSH_FX_PERMISSION_DENIED
        );
        // Victim permissions must remain untouched.
        assert_eq!(fs::metadata(&victim).unwrap().mode() & 0o777, 0o600);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn directories_rename_posix_rename_links_statvfs_and_limits() {
        let dir = temp_dir("dirops");
        let mut sess = init_session(&dir);

        // MKDIR + REALPATH.
        let mk = mk_req(SSH_FXP_MKDIR, |w| {
            w.put_u32(1);
            w.put_str("sub");
            Attrs {
                permissions: Some(0o755),
                ..Attrs::default()
            }
            .encode(w);
        });
        assert_eq!(parse_status(&sess.handle_packet(&mk).unwrap()).1, SSH_FX_OK);

        let rp = mk_req(SSH_FXP_REALPATH, |w| {
            w.put_u32(2);
            w.put_str("sub/..");
        });
        let rp_resp = sess.handle_packet(&rp).unwrap();
        let mut rpr = WireReader::new(&rp_resp[4..]);
        assert_eq!(rpr.u8(), Some(SSH_FXP_NAME));
        assert_eq!(rpr.u32(), Some(2));
        assert_eq!(rpr.u32(), Some(1));
        assert_eq!(rpr.string().unwrap(), fs::canonicalize(&dir).unwrap());

        // Create two files; standard RENAME refuses overwrite, posix-rename allows it.
        fs::write(&format!("{dir}/a"), b"aaa").unwrap();
        fs::write(&format!("{dir}/b"), b"bbb").unwrap();

        let ren_fail = mk_req(SSH_FXP_RENAME, |w| {
            w.put_u32(3);
            w.put_str("a");
            w.put_str("b");
        });
        assert_eq!(
            parse_status(&sess.handle_packet(&ren_fail).unwrap()).1,
            SSH_FX_FAILURE
        );

        let pren = mk_req(SSH_FXP_EXTENDED, |w| {
            w.put_u32(4);
            w.put_str(EXT_POSIX_RENAME);
            w.put_str("a");
            w.put_str("b");
        });
        assert_eq!(
            parse_status(&sess.handle_packet(&pren).unwrap()).1,
            SSH_FX_OK
        );
        assert_eq!(fs::read(&format!("{dir}/b")).unwrap(), b"aaa");

        // HARDLINK + SYMLINK + READLINK + LSTAT.
        let hl = mk_req(SSH_FXP_EXTENDED, |w| {
            w.put_u32(5);
            w.put_str(EXT_HARDLINK);
            w.put_str("b");
            w.put_str("b_hard");
        });
        assert_eq!(parse_status(&sess.handle_packet(&hl).unwrap()).1, SSH_FX_OK);
        assert_eq!(fs::read(&format!("{dir}/b_hard")).unwrap(), b"aaa");

        let sl = mk_req(SSH_FXP_SYMLINK, |w| {
            w.put_u32(6);
            w.put_str("b");
            w.put_str("b_sym");
        });
        assert_eq!(parse_status(&sess.handle_packet(&sl).unwrap()).1, SSH_FX_OK);

        let rl = mk_req(SSH_FXP_READLINK, |w| {
            w.put_u32(7);
            w.put_str("b_sym");
        });
        let rl_resp = sess.handle_packet(&rl).unwrap();
        let mut rlr = WireReader::new(&rl_resp[4..]);
        assert_eq!(rlr.u8(), Some(SSH_FXP_NAME));
        let _ = (rlr.u32(), rlr.u32());
        assert_eq!(rlr.string().unwrap(), "b");

        let ls = mk_req(SSH_FXP_LSTAT, |w| {
            w.put_u32(8);
            w.put_str("b_sym");
        });
        let ls_resp = sess.handle_packet(&ls).unwrap();
        let mut lsr = WireReader::new(&ls_resp[4..]);
        assert_eq!(lsr.u8(), Some(SSH_FXP_ATTRS));
        let _ = lsr.u32();
        let lattrs = Attrs::decode(&mut lsr).unwrap();
        assert_eq!(lattrs.permissions.unwrap() & 0o17_0000, 0o12_0000);

        // OPENDIR + READDIR + EOF.
        let od = mk_req(SSH_FXP_OPENDIR, |w| {
            w.put_u32(9);
            w.put_str(".");
        });
        let od_resp = sess.handle_packet(&od).unwrap();
        let mut odr = WireReader::new(&od_resp[4..]);
        assert_eq!(odr.u8(), Some(SSH_FXP_HANDLE));
        let _ = odr.u32();
        let dhandle = odr.bytes().unwrap().to_vec();

        let rd = mk_req(SSH_FXP_READDIR, |w| {
            w.put_u32(10);
            w.put_bytes(&dhandle);
        });
        let rd_resp = sess.handle_packet(&rd).unwrap();
        let mut rdr = WireReader::new(&rd_resp[4..]);
        assert_eq!(rdr.u8(), Some(SSH_FXP_NAME));
        let _ = rdr.u32();
        let count = rdr.u32().unwrap();
        assert!(count >= 5);

        let rd_eof = mk_req(SSH_FXP_READDIR, |w| {
            w.put_u32(11);
            w.put_bytes(&dhandle);
        });
        assert_eq!(
            parse_status(&sess.handle_packet(&rd_eof).unwrap()).1,
            SSH_FX_EOF
        );

        // LIMITS extension.
        let lim = mk_req(SSH_FXP_EXTENDED, |w| {
            w.put_u32(12);
            w.put_str(EXT_LIMITS);
        });
        let lim_resp = sess.handle_packet(&lim).unwrap();
        let mut lr = WireReader::new(&lim_resp[4..]);
        assert_eq!(lr.u8(), Some(SSH_FXP_EXTENDED_REPLY));
        assert_eq!(lr.u32(), Some(12));
        assert_eq!(lr.u64(), Some(u64::from(MAX_PACKET_LEN)));
        assert_eq!(lr.u64(), Some(u64::from(MAX_READ_LEN)));
        assert_eq!(lr.u64(), Some(u64::from(MAX_WRITE_LEN)));
        assert_eq!(lr.u64(), Some(MAX_OPEN_HANDLES as u64));

        // STATVFS extension.
        let sv = mk_req(SSH_FXP_EXTENDED, |w| {
            w.put_u32(13);
            w.put_str(EXT_STATVFS);
            w.put_str(".");
        });
        let sv_resp = sess.handle_packet(&sv).unwrap();
        let mut svr = WireReader::new(&sv_resp[4..]);
        assert_eq!(svr.u8(), Some(SSH_FXP_EXTENDED_REPLY));
        assert_eq!(svr.u32(), Some(13));
        assert!(svr.u64().unwrap() > 0);

        // RMDIR & REMOVE.
        let rm = mk_req(SSH_FXP_REMOVE, |w| {
            w.put_u32(14);
            w.put_str("b_sym");
        });
        assert_eq!(parse_status(&sess.handle_packet(&rm).unwrap()).1, SSH_FX_OK);
        let rmd = mk_req(SSH_FXP_RMDIR, |w| {
            w.put_u32(15);
            w.put_str("sub");
        });
        assert_eq!(
            parse_status(&sess.handle_packet(&rmd).unwrap()).1,
            SSH_FX_OK
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_zero_length_returns_empty_data_not_eof() {
        let dir = temp_dir("read0");
        let mut sess = init_session(&dir);
        fs::write(&format!("{dir}/f.txt"), b"hello").unwrap();
        let open = mk_req(SSH_FXP_OPEN, |w| {
            w.put_u32(1);
            w.put_str("f.txt");
            w.put_u32(SSH_FXF_READ);
            Attrs::default().encode(w);
        });
        let resp = sess.handle_packet(&open).unwrap();
        let mut r = WireReader::new(&resp[4..]);
        assert_eq!(r.u8(), Some(SSH_FXP_HANDLE));
        let _ = r.u32();
        let handle = r.bytes().unwrap().to_vec();

        let read0 = mk_req(SSH_FXP_READ, |w| {
            w.put_u32(2);
            w.put_bytes(&handle);
            w.put_u64(0);
            w.put_u32(0);
        });
        let rresp = sess.handle_packet(&read0).unwrap();
        let mut rr = WireReader::new(&rresp[4..]);
        assert_eq!(
            rr.u8(),
            Some(SSH_FXP_DATA),
            "zero-length read must return DATA, not EOF"
        );
        assert_eq!(rr.u32(), Some(2));
        assert_eq!(rr.bytes().unwrap(), b"");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fstat_supports_open_directory_handles() {
        let dir = temp_dir("fstatdir");
        let mut sess = init_session(&dir);
        let od = mk_req(SSH_FXP_OPENDIR, |w| {
            w.put_u32(1);
            w.put_str(".");
        });
        let od_resp = sess.handle_packet(&od).unwrap();
        let mut odr = WireReader::new(&od_resp[4..]);
        assert_eq!(odr.u8(), Some(SSH_FXP_HANDLE));
        let _ = odr.u32();
        let dhandle = odr.bytes().unwrap().to_vec();

        let fstat = mk_req(SSH_FXP_FSTAT, |w| {
            w.put_u32(2);
            w.put_bytes(&dhandle);
        });
        let resp = sess.handle_packet(&fstat).unwrap();
        let mut r = WireReader::new(&resp[4..]);
        assert_eq!(
            r.u8(),
            Some(SSH_FXP_ATTRS),
            "FSTAT on dir handle must return ATTRS"
        );
        assert_eq!(r.u32(), Some(2));
        let attrs = Attrs::decode(&mut r).unwrap();
        assert_eq!(attrs.permissions.unwrap() & 0o17_0000, 0o04_0000);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fsetstat_does_not_truncate_before_verified_path_check() {
        let dir = temp_dir("fsetstat_order");
        let mut sess = init_session(&dir);

        let victim = format!("{dir}/victim.txt");
        fs::write(&victim, b"secret").unwrap();
        fs::set_permissions(&victim, fs::Permissions::from_mode(0o600)).unwrap();

        let open = mk_req(SSH_FXP_OPEN, |w| {
            w.put_u32(1);
            w.put_str("target.txt");
            w.put_u32(SSH_FXF_READ | SSH_FXF_WRITE | SSH_FXF_CREAT | SSH_FXF_TRUNC);
            Attrs::default().encode(w);
        });
        let resp = sess.handle_packet(&open).unwrap();
        let mut r = WireReader::new(&resp[4..]);
        assert_eq!(r.u8(), Some(SSH_FXP_HANDLE));
        let _ = r.u32();
        let handle = r.bytes().unwrap().to_vec();

        let wr = mk_req(SSH_FXP_WRITE, |w| {
            w.put_u32(2);
            w.put_bytes(&handle);
            w.put_u64(0);
            w.put_bytes(b"original-11");
        });
        assert_eq!(parse_status(&sess.handle_packet(&wr).unwrap()).1, SSH_FX_OK);

        // Swap target.txt with symlink to victim.txt.
        let target = format!("{dir}/target.txt");
        fs::remove_file(&target).unwrap();
        fs::symlink(&victim, &target).unwrap();

        // Request BOTH truncation and permissions change.
        let fset = mk_req(SSH_FXP_FSETSTAT, |w| {
            w.put_u32(3);
            w.put_bytes(&handle);
            Attrs {
                size: Some(0),
                permissions: Some(0o666),
                ..Attrs::default()
            }
            .encode(w);
        });
        assert_eq!(
            parse_status(&sess.handle_packet(&fset).unwrap()).1,
            SSH_FX_PERMISSION_DENIED
        );

        // Open file must NOT have been truncated to 0 before verified_path failed!
        let fstat = mk_req(SSH_FXP_FSTAT, |w| {
            w.put_u32(4);
            w.put_bytes(&handle);
        });
        let fresp = sess.handle_packet(&fstat).unwrap();
        let mut fr = WireReader::new(&fresp[4..]);
        assert_eq!(fr.u8(), Some(SSH_FXP_ATTRS));
        let _ = fr.u32();
        let attrs = Attrs::decode(&mut fr).unwrap();
        assert_eq!(
            attrs.size,
            Some(11),
            "file must not be truncated on failed verified_path"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn canonical_target_path_resolves_symlink_before_dotdot() {
        let dir = temp_dir("symdotdot");
        let real_sub = format!("{dir}/real/sub");
        fs::create_dir_all(&real_sub).unwrap();
        let link = format!("{dir}/link");
        fs::symlink(&real_sub, &link).unwrap();

        let mut sess = init_session(&dir);
        let open = mk_req(SSH_FXP_OPEN, |w| {
            w.put_u32(1);
            w.put_str("link/../created.txt");
            w.put_u32(SSH_FXF_WRITE | SSH_FXF_CREAT | SSH_FXF_TRUNC);
            Attrs::default().encode(w);
        });
        let resp = sess.handle_packet(&open).unwrap();
        let mut r = WireReader::new(&resp[4..]);
        assert_eq!(r.u8(), Some(SSH_FXP_HANDLE));
        assert!(
            fs::symlink_metadata(&format!("{dir}/real/created.txt")).is_ok(),
            "link/../created.txt must resolve inside dir/real, not dir"
        );
        assert!(fs::symlink_metadata(&format!("{dir}/created.txt")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_masks_special_mode_bits() {
        let dir = temp_dir("specialbits");
        let mut sess = init_session(&dir);
        let open = mk_req(SSH_FXP_OPEN, |w| {
            w.put_u32(1);
            w.put_str("suid.bin");
            w.put_u32(SSH_FXF_WRITE | SSH_FXF_CREAT | SSH_FXF_TRUNC);
            Attrs {
                permissions: Some(0o6755),
                ..Attrs::default()
            }
            .encode(w);
        });
        let resp = sess.handle_packet(&open).unwrap();
        let mut r = WireReader::new(&resp[4..]);
        assert_eq!(r.u8(), Some(SSH_FXP_HANDLE));
        let mode = fs::symlink_metadata(&format!("{dir}/suid.bin"))
            .unwrap()
            .mode();
        assert_eq!(
            mode & 0o7000,
            0,
            "special mode bits must be masked off in op_open"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn opendir_streams_lazily_across_multiple_batches() {
        let dir = temp_dir("lazy_readdir");
        for i in 0..150 {
            fs::write(&format!("{dir}/file_{i:03}.txt"), b"x").unwrap();
        }
        let mut sess = init_session(&dir);
        let od = mk_req(SSH_FXP_OPENDIR, |w| {
            w.put_u32(1);
            w.put_str(".");
        });
        let od_resp = sess.handle_packet(&od).unwrap();
        let mut odr = WireReader::new(&od_resp[4..]);
        assert_eq!(odr.u8(), Some(SSH_FXP_HANDLE));
        let _ = odr.u32();
        let dhandle = odr.bytes().unwrap().to_vec();

        let mut seen = Vec::new();
        let mut batches = 0usize;
        for req_id in 2..20u32 {
            let rd = mk_req(SSH_FXP_READDIR, |w| {
                w.put_u32(req_id);
                w.put_bytes(&dhandle);
            });
            let resp = sess.handle_packet(&rd).unwrap();
            let mut r = WireReader::new(&resp[4..]);
            match r.u8() {
                Some(SSH_FXP_NAME) => {
                    batches += 1;
                    let _ = r.u32();
                    let count = r.u32().unwrap() as usize;
                    assert!(count > 0 && count <= READDIR_BATCH);
                    for _ in 0..count {
                        let name = r.string().unwrap().to_string();
                        let _long = r.string().unwrap();
                        let _attrs = Attrs::decode(&mut r).unwrap();
                        seen.push(name);
                    }
                }
                Some(SSH_FXP_STATUS) => {
                    let _ = r.u32();
                    assert_eq!(r.u32(), Some(SSH_FX_EOF));
                    break;
                }
                other => panic!("unexpected packet type {other:?}"),
            }
        }
        assert!(batches >= 3, "expected >= 3 lazy batches, got {batches}");
        assert_eq!(seen.len(), 152, "150 files plus . and ..");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_longname_handles_extreme_timestamps_without_overflow() {
        let st = Stat {
            mtime: i64::MIN,
            ..Stat::default()
        };
        let line = format_longname("ancient", &st, Some("alice"), Some("alice"), i64::MAX);
        assert!(line.ends_with(" ancient"));
    }

    #[test]
    fn run_fds_drains_all_pipelined_packets_after_stdin_eof() {
        use fe_ulib::io as uio;
        use fe_ulib::poll::AsFd;

        let dir = temp_dir("eof_drain");
        let data = alloc::vec![0x5Au8; 128 * 1024];
        fs::write(&format!("{dir}/blob.bin"), &data).unwrap();

        let (c2s_read, mut c2s_write) = uio::pipe().unwrap();
        let (mut s2c_read, s2c_write) = uio::pipe().unwrap();

        let in_raw = c2s_read.as_raw_fd();
        let out_raw = s2c_write.as_raw_fd();
        let dir_clone = dir.clone();

        // Spawn server loop on a thread.
        let srv = std::thread::spawn(move || {
            let code = unsafe { run_fds(in_raw, out_raw, dir_clone) };
            drop(c2s_read);
            drop(s2c_write);
            code
        });

        let read_pkt = |r: &mut PipeReader| -> Vec<u8> {
            let mut hdr = [0u8; 4];
            let mut got = 0;
            while got < 4 {
                match r.read(&mut hdr[got..]) {
                    Ok(0) => panic!("unexpected EOF reading header"),
                    Ok(n) => got += n,
                    Err(Errno::EINTR) => {}
                    Err(e) => panic!("read header failed: {e}"),
                }
            }
            let len = u32::from_be_bytes(hdr) as usize;
            let mut body = alloc::vec![0u8; len];
            let mut b = 0;
            while b < len {
                match r.read(&mut body[b..]) {
                    Ok(0) => panic!("unexpected EOF reading body"),
                    Ok(n) => b += n,
                    Err(Errno::EINTR) => {}
                    Err(e) => panic!("read body failed: {e}"),
                }
            }
            body
        };

        // 1. INIT + OPEN synchronously to obtain handle.
        let mut init = WireWriter::new(SSH_FXP_INIT);
        init.put_u32(3);
        c2s_write.write_all(&init.finish()).unwrap();
        let ver = read_pkt(&mut s2c_read);
        assert_eq!(ver[0], SSH_FXP_VERSION);

        let mut open = WireWriter::new(SSH_FXP_OPEN);
        open.put_u32(1);
        open.put_str("blob.bin");
        open.put_u32(SSH_FXF_READ);
        Attrs::default().encode(&mut open);
        c2s_write.write_all(&open.finish()).unwrap();
        let hresp = read_pkt(&mut s2c_read);
        let mut hr = WireReader::new(&hresp);
        assert_eq!(hr.u8(), Some(SSH_FXP_HANDLE));
        assert_eq!(hr.u32(), Some(1));
        let handle = hr.bytes().unwrap().to_vec();

        // 2. Pipeline 16 x 128 KiB READ requests (~2 MiB of replies > MAX_QUEUED_OUTPUT = 1 MiB)
        // and immediately close stdin so stdin_eof arrives while packets are still buffered.
        let total_reads: u32 = 16;
        let mut batch = Vec::new();
        for i in 0..total_reads {
            let mut rd = WireWriter::new(SSH_FXP_READ);
            rd.put_u32(100 + i);
            rd.put_bytes(&handle);
            rd.put_u64(0);
            rd.put_u32(128 * 1024);
            batch.extend_from_slice(&rd.finish());
        }
        c2s_write.write_all(&batch).unwrap();
        drop(c2s_write); // immediate stdin EOF!

        // 3. Read ALL 16 DATA replies and verify server exits cleanly with 0.
        for i in 0..total_reads {
            let pkt = read_pkt(&mut s2c_read);
            let mut rr = WireReader::new(&pkt);
            assert_eq!(rr.u8(), Some(SSH_FXP_DATA));
            assert_eq!(rr.u32(), Some(100 + i));
            let payload = rr.bytes().unwrap();
            assert_eq!(payload.len(), 128 * 1024);
        }
        let code = srv.join().unwrap();
        assert_eq!(
            code, 0,
            "clean EOF after draining all buffered packets must exit 0"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_fds_returns_nonzero_on_truncated_trailing_packet_at_eof() {
        use fe_ulib::io as uio;
        use fe_ulib::poll::AsFd;

        let dir = temp_dir("eof_trunc");
        let (c2s_read, mut c2s_write) = uio::pipe().unwrap();
        let (mut s2c_read, s2c_write) = uio::pipe().unwrap();

        let in_raw = c2s_read.as_raw_fd();
        let out_raw = s2c_write.as_raw_fd();
        let dir_clone = dir.clone();

        let srv = std::thread::spawn(move || {
            let code = unsafe { run_fds(in_raw, out_raw, dir_clone) };
            drop(c2s_read);
            drop(s2c_write);
            code
        });

        let mut init = WireWriter::new(SSH_FXP_INIT);
        init.put_u32(3);
        let mut wire = init.finish();
        // Append a truncated header claiming 50 bytes with only 2 body bytes.
        wire.extend_from_slice(&50u32.to_be_bytes());
        wire.extend_from_slice(&[SSH_FXP_REALPATH, 0]);
        c2s_write.write_all(&wire).unwrap();
        drop(c2s_write);

        // Drain stdout until EOF.
        let mut sink = [0u8; 256];
        while let Ok(n) = s2c_read.read(&mut sink) {
            if n == 0 {
                break;
            }
        }
        let code = srv.join().unwrap();
        assert_eq!(
            code, 1,
            "truncated trailing bytes at EOF must exit non-zero"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
