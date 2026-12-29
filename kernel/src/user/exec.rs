//! Loading and starting programs.
//!
//! Programs are static ELF files for AArch64. Code and constants of programs in the ramdisk are mapped
//! where they are, so all copies of a program share them. Everything else is copied.

use super::calls::Call;
use super::table::{self, Session};
use super::{Identity, Process};
use crate::arch::trap::TrapFrame;
use crate::file::tree::{self, Node};
use crate::file::{Descriptors, OpenFile};
use crate::mm::paging::Prot;
use crate::mm::space::{AddressSpace, Backing};
use crate::mm::{PAGE_SIZE, page_up, virt_to_phys};
use crate::sched;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use fe_abi::fs::{PATH_MAX, open};
use fe_abi::process::*;
use fe_abi::{Errno, Result, USER_END, USER_MMAP_BASE, USER_STACK_SIZE, USER_STACK_TOP};

/// Limit for all arguments and environment strings together.
const MAX_ARGUMENT_BYTES: usize = 512 << 10;
const MAX_ARGUMENTS: usize = 16 << 10;
/// Nothing is mapped below this address, so that using a null pointer is noticed.
const LOWEST: usize = 0x1_0000;
const COPY: usize = 64 << 10;

const PT_LOAD: u32 = 1;
const PT_INTERP: u32 = 3;
const PT_TLS: u32 = 7;

const DATA: Prot = Prot {
    write: true,
    exec: false,
};

fn field<const N: usize>(d: &[u8], at: usize) -> Result<u64> {
    let bytes = d.get(at..at + N).ok_or(Errno::ENOEXEC)?;
    Ok(bytes.iter().rev().fold(0, |v, &b| v << 8 | b as u64))
}

fn read_exact(node: &Node, mut at: u64, mut buf: &mut [u8]) -> Result<()> {
    while !buf.is_empty() {
        let n = node.read(at, buf)?;
        if n == 0 {
            return Err(Errno::ENOEXEC);
        }
        at += n as u64;
        buf = &mut buf[n..];
    }
    Ok(())
}

/// Maps a program into a new address space and returns it with the address of the first instruction.
fn load(node: &Node, owner_uid: u32) -> Result<(Arc<AddressSpace>, usize)> {
    let mut head = [0; 64];
    read_exact(node, 0, &mut head)?;
    // 64 bit, little endian, version 1
    if head[..7] != *b"\x7FELF\x02\x01\x01"
        || field::<2>(&head, 16)? != 2
        || field::<2>(&head, 18)? != 183
        || field::<2>(&head, 54)? != 56
    {
        return Err(Errno::ENOEXEC);
    }
    let entry = field::<8>(&head, 24)? as usize;
    let count = field::<2>(&head, 56)? as usize;
    if count == 0 || count > 16 {
        return Err(Errno::ENOEXEC);
    }
    let mut table = alloc::vec![0; count * 56];
    read_exact(node, field::<8>(&head, 32)?, &mut table)?;

    let size = node.stat()?.size;
    let ramdisk = tree::ramdisk_data(node);
    let space = AddressSpace::new_for(owner_uid)?;
    let mut entry_ok = false;
    for h in table.as_chunks::<56>().0 {
        let kind = field::<4>(h, 0)? as u32;
        let flags = field::<4>(h, 4)?;
        let offset = field::<8>(h, 8)?;
        let address = field::<8>(h, 16)? as usize;
        let in_file = field::<8>(h, 32)? as usize;
        let in_memory = field::<8>(h, 40)? as usize;
        match kind {
            PT_LOAD if in_memory > 0 => {}
            PT_INTERP => return Err(Errno::ENOEXEC),
            PT_TLS if in_memory > 0 => return Err(Errno::ENOEXEC),
            _ => continue,
        }
        let end = address.checked_add(in_memory).ok_or(Errno::ENOEXEC)?;
        let file_end = offset.checked_add(in_file as u64).ok_or(Errno::ENOEXEC)?;
        let prot = Prot {
            write: flags & 2 != 0,
            exec: flags & 1 != 0,
        };
        if address < LOWEST
            || end > USER_MMAP_BASE
            || in_file > in_memory
            || file_end > size
            || (prot.write && prot.exec)
        {
            return Err(Errno::ENOEXEC);
        }
        let first = address & !(PAGE_SIZE - 1);
        let len = page_up(end) - first;
        entry_ok |= prot.exec && (address..end).contains(&entry);
        let taken = |e| match e {
            // Two parts on one page
            Errno::EEXIST => Errno::ENOEXEC,
            e => e,
        };
        if let Some(data) = ramdisk
            && !prot.write
            && in_file == in_memory
            && offset as usize % PAGE_SIZE == address % PAGE_SIZE
        {
            let start = data.as_ptr() as usize + (offset as usize & !(PAGE_SIZE - 1));
            let backing = Backing::Physical {
                phys: virt_to_phys(start),
                uncached: false,
            };
            space
                .map(Some(first), len, Some(prot), backing)
                .map_err(taken)?;
            continue;
        }
        space
            .map(Some(first), len, Some(prot), Backing::Anonymous)
            .map_err(taken)?;
        let mut buf = alloc::vec![0; in_file.min(COPY)];
        let mut done = 0;
        while done < in_file {
            let n = (in_file - done).min(COPY);
            read_exact(node, offset + done as u64, &mut buf[..n])?;
            space.load(address + done, &buf[..n], prot.exec)?;
            done += n;
        }
    }
    if !entry_ok {
        return Err(Errno::ENOEXEC);
    }
    space.map(
        Some(USER_STACK_TOP - USER_STACK_SIZE),
        USER_STACK_SIZE,
        Some(DATA),
        Backing::Anonymous,
    )?;
    Ok((space, entry))
}

/// Puts arguments and environment at the top of the stack. Returns the address of the StartInfo, which
/// is the first stack pointer as well.
fn push_arguments(space: &AddressSpace, args: &[Vec<u8>], env: &[Vec<u8>]) -> Result<usize> {
    let strings = args.iter().chain(env);
    let texts: usize = strings.clone().map(|s| s.len()).sum();
    let head = size_of::<StartInfo>() + (args.len() + env.len()) * size_of::<Str>();
    let total = (head + texts).next_multiple_of(16);
    let base = USER_STACK_TOP - total;
    let mut block = Vec::new();
    block.try_reserve_exact(total).map_err(|_| Errno::ENOMEM)?;
    let list = base + size_of::<StartInfo>();
    for word in [
        args.len(),
        list,
        env.len(),
        list + args.len() * size_of::<Str>(),
    ] {
        block.extend_from_slice(&word.to_le_bytes());
    }
    let mut at = base + head;
    for s in strings.clone() {
        block.extend_from_slice(&at.to_le_bytes());
        block.extend_from_slice(&s.len().to_le_bytes());
        at += s.len();
    }
    for s in strings {
        block.extend_from_slice(s);
    }
    space.write(base, &block)?;
    Ok(base)
}

/// Everything about a program that is going to start.
struct Plan {
    path: String,
    args: Vec<Vec<u8>>,
    env: Vec<Vec<u8>>,
    /// Directory that a relative path starts from.
    origin: Arc<Node>,
    directory: Arc<Node>,
    identity: Identity,
    files: Descriptors,
    ignored_signals: u32,
    nice: i32,
}

/// Opens the program. A script that starts with "#!" is replaced by its interpreter.
fn open_program(plan: &mut Plan) -> Result<Node> {
    let vfs = tree::vfs();
    let node = vfs.open_exec(&plan.identity.cred, &plan.origin, &plan.path)?;
    let mut start = [0; 256];
    let n = node.read(0, &mut start)?;
    let Some(line) = start[..n].strip_prefix(b"#!") else {
        return Ok(node);
    };
    let end = line
        .iter()
        .position(|&b| b == b'\n')
        .ok_or(Errno::ENOEXEC)?;
    let line = core::str::from_utf8(&line[..end])
        .map_err(|_| Errno::ENOEXEC)?
        .trim();
    let (interpreter, option) = match line.split_once([' ', '\t']) {
        Some((i, o)) => (i, Some(o.trim())),
        None => (line, None),
    };
    if interpreter.is_empty() {
        return Err(Errno::ENOEXEC);
    }
    let mut args = alloc::vec![Vec::from(interpreter)];
    args.extend(option.map(Vec::from));
    args.push(Vec::from(plan.path.as_bytes()));
    args.extend(plan.args.drain(..).skip(1));
    plan.args = args;
    // `load` refuses an interpreter that is a script itself.
    vfs.open_exec(&plan.identity.cred, &plan.origin, interpreter)
}

/// Creates the process with its first thread, which does not run yet.
fn create(pid: sched::ReservedId, mut plan: Plan) -> Result<(Arc<Process>, Arc<sched::Thread>)> {
    let node = open_program(&mut plan)?;
    let (space, entry) = load(&node, plan.identity.real_uid)?;
    let stack = push_arguments(&space, &plan.args, &plan.env)?;
    let stat = node.stat()?;
    if !node.nosuid() {
        if stat.mode & 0o4000 != 0 {
            plan.identity.cred.uid = stat.uid;
        }
        if stat.mode & 0o2000 != 0 {
            plan.identity.cred.gid = stat.gid;
        }
    }
    let name = plan.path.rsplit('/').next().unwrap_or("");
    let process = Arc::new(Process::new(
        pid.id(),
        String::from(name),
        space,
        plan.files,
        plan.identity,
        plan.directory,
        plan.ignored_signals,
        plan.nice,
    ));
    let mut frame = TrapFrame {
        sp: stack as u64,
        pc: entry as u64,
        ..TrapFrame::default()
    };
    frame.x[0] = stack as u64;
    let thread = sched::new_user(process.clone(), pid, name, frame, 0, plan.nice)?;
    if let Err(e) = process.add_thread(&thread) {
        sched::discard(thread);
        return Err(e);
    }
    Ok((process, thread))
}

/// Starts process 1.
pub fn start_first(args: &[&str], files: &[Arc<OpenFile>]) -> Result<()> {
    let path = args.first().ok_or(Errno::EINVAL)?;
    let root = Arc::new(tree::vfs().root_dir()?);
    let table = Descriptors::new();
    for (i, f) in files.iter().enumerate() {
        table.put(i as i32, f.clone(), false)?;
    }
    let plan = Plan {
        path: String::from(*path),
        args: args.iter().map(|a| Vec::from(a.as_bytes())).collect(),
        env: Vec::new(),
        origin: root.clone(),
        directory: root,
        identity: Identity::root(),
        files: table,
        ignored_signals: 0,
        nice: 0,
    };
    let slot = table::reserve(0)?;
    let pid = sched::reserve_specific_id(1)?;
    let (process, thread) = create(pid, plan)?;
    slot.insert(process, 0, 1, Session::new(1));
    sched::start(&thread);
    Ok(())
}

/// Reads a list of strings.
fn strings(c: &Call, list: usize, count: usize, bytes: &mut usize) -> Result<Vec<Vec<u8>>> {
    if count > MAX_ARGUMENTS {
        return Err(Errno::E2BIG);
    }
    let raw = c
        .space()
        .read_vec(list, count * size_of::<Str>(), usize::MAX)?;
    let mut out = Vec::new();
    for pair in raw.as_chunks::<{ size_of::<Str>() }>().0 {
        let at = field::<8>(pair, 0)? as usize;
        let len = field::<8>(pair, 8)? as usize;
        *bytes = bytes.saturating_add(len);
        if *bytes > MAX_ARGUMENT_BYTES {
            return Err(Errno::E2BIG);
        }
        out.push(c.space().read_vec(at, len, MAX_ARGUMENT_BYTES)?);
    }
    Ok(out)
}

/// SPAWN
pub fn spawn(c: &Call) -> Result<usize> {
    let me = c.process;
    let a: SpawnArgs = c.space().get(c.args[0])?;
    let new_session = a.flags & SPAWN_NEW_SESSION != 0;
    let known = SPAWN_NEW_SESSION | SPAWN_NEW_PGROUP | SPAWN_FOREGROUND;
    if a.flags & !known != 0 || (a.ctty >= 0 && !new_session) || a.pgid < 0 {
        return Err(Errno::EINVAL);
    }
    let string = |s: Str| c.space().read_string(s.ptr as usize, s.len, PATH_MAX);
    let path = string(a.path)?;
    let cwd = string(a.cwd)?;
    let mut bytes = 0;
    let args = strings(c, a.argv as usize, a.argc, &mut bytes)?;
    let env = strings(c, a.envp as usize, a.envc, &mut bytes)?;

    if a.group_count > fe_abi::process::MAX_GROUPS {
        return Err(Errno::EINVAL);
    }
    let mut identity = (*me.identity()).clone();
    if a.uid != KEEP_ID || a.gid != KEEP_ID || a.group_count > 0 {
        let uid = if a.uid == KEEP_ID {
            identity.cred.uid
        } else {
            a.uid
        };
        let gid = if a.gid == KEEP_ID {
            identity.cred.gid
        } else {
            a.gid
        };
        let same = uid == identity.cred.uid && gid == identity.cred.gid && a.group_count == 0;
        if !identity.is_root() && !same {
            return Err(Errno::EPERM);
        }
        let mut groups = Vec::with_capacity(a.group_count);
        if a.group_count > 0 {
            let raw = c.space().read_vec(
                a.groups as usize,
                a.group_count * 4,
                fe_abi::process::MAX_GROUPS * 4,
            )?;
            for chunk in raw.as_chunks::<4>().0 {
                groups.push(u32::from_le_bytes(*chunk));
            }
        }
        identity = Identity {
            cred: fe_vfs::Cred { uid, gid, groups },
            real_uid: uid,
            real_gid: gid,
        };
    }
    let slot = table::reserve(identity.real_uid)?;

    let files = Descriptors::new();
    if a.fd_count > Descriptors::MAX {
        return Err(Errno::EINVAL);
    }
    let raw = c
        .space()
        .read_vec(a.fds as usize, a.fd_count * size_of::<FdMap>(), usize::MAX)?;
    for pair in raw.as_chunks::<{ size_of::<FdMap>() }>().0 {
        let parent = field::<4>(pair, 0)? as i32;
        let child = field::<4>(pair, 4)? as i32;
        files.put(child, me.files.get(parent)?, false)?;
    }

    let origin = me.directory()?;
    let directory = if cwd.is_empty() {
        origin.clone()
    } else {
        Arc::new(tree::vfs().chdir(&identity.cred, &origin, &cwd)?)
    };
    let terminal = if a.ctty >= 0 {
        let file = files.get(a.ctty)?;
        let tty = file.object().controlling_terminal().ok_or(Errno::ENOTTY)?;
        // Acquiring a controlling terminal grants /dev/tty access to the session, so both
        // read and write access on the passed descriptor are required.
        file.need(open::READ).map_err(|_| Errno::EACCES)?;
        file.need(open::WRITE).map_err(|_| Errno::EACCES)?;
        Some(tty)
    } else {
        None
    };

    let pid = sched::reserve_id()?;
    let pid_num = pid.id();
    let own_session = table::session_of(me.pid).ok_or(Errno::ESRCH)?;
    let session = if new_session {
        Session::new(pid_num)
    } else {
        own_session
    };
    let group = if new_session || a.flags & SPAWN_NEW_PGROUP != 0 {
        pid_num
    } else if a.pgid != 0 {
        if !table::group_in_session(a.pgid, session.id) {
            return Err(Errno::EPERM);
        }
        a.pgid
    } else {
        table::group_of(me.pid).ok_or(Errno::ESRCH)?
    };

    if a.flags & SPAWN_FOREGROUND != 0 && !new_session {
        let caller_group = table::group_of(me.pid).ok_or(Errno::ESRCH)?;
        let check_group = if a.flags & SPAWN_NEW_PGROUP != 0 {
            caller_group
        } else {
            group
        };
        if let Some(tty) = session.terminal() {
            tty.may_set_foreground(session.id, check_group)?;
        }
    }

    let plan = Plan {
        path,
        args,
        env,
        origin,
        directory,
        identity,
        files,
        ignored_signals: me.ignored_signals(),
        nice: me.nice(),
    };
    let (process, thread) = create(pid, plan)?;
    if let Some(tty) = terminal {
        if let Err(e) = tty.acquire(session.id, group) {
            sched::discard(thread);
            return Err(e);
        }
        session.set_terminal(Some(tty));
    }
    slot.insert(process, me.pid, group, session.clone());
    if a.flags & SPAWN_FOREGROUND != 0
        && let Some(tty) = session.terminal()
    {
        tty.set_foreground(group);
    }
    sched::start(&thread);
    Ok(pid_num as usize)
}

/// THREAD_CREATE
pub fn thread_create(c: &Call) -> Result<usize> {
    let [entry, argument, stack, tls, ..] = c.args;
    if entry >= USER_END || stack > USER_END || !stack.is_multiple_of(16) {
        return Err(Errno::EINVAL);
    }
    let id = sched::reserve_id()?;
    let tid = id.id();
    let mut frame = TrapFrame {
        sp: stack as u64,
        pc: entry as u64,
        ..TrapFrame::default()
    };
    frame.x[0] = argument as u64;
    let me = c.process;
    let thread = sched::new_user(me.clone(), id, &me.name, frame, tls as u64, me.nice())?;
    if let Err(e) = me.add_thread(&thread) {
        sched::discard(thread);
        return Err(e);
    }
    sched::start(&thread);
    Ok(tid as usize)
}
