//! MMAP, MUNMAP and MPROTECT.

use super::calls::Call;
use crate::mm::paging::Prot;
use crate::mm::space::Backing;
use crate::mm::{PAGE_SIZE, frame};
use fe_abi::process::{PROT_EXEC, PROT_READ, PROT_WRITE};
use fe_abi::{Errno, Result, USER_END};

/// No access at all gives None. Memory is never writable and executable at the same time.
fn prot(bits: usize) -> Result<Option<Prot>> {
    let bits = u32::try_from(bits).map_err(|_| Errno::EINVAL)?;
    if bits & !(PROT_READ | PROT_WRITE | PROT_EXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    let p = Prot {
        write: bits & PROT_WRITE != 0,
        exec: bits & PROT_EXEC != 0,
    };
    if p.write && p.exec {
        return Err(Errno::EACCES);
    }
    Ok((bits != 0).then_some(p))
}

pub fn map(c: &Call) -> Result<usize> {
    let prot = prot(c.args[1])?;
    // More than the machine has can never be used.
    if c.args[0] / PAGE_SIZE > frame::stats().0 {
        return Err(Errno::ENOMEM);
    }
    c.space().map(None, c.args[0], prot, Backing::Anonymous)
}

pub fn unmap(c: &Call) -> Result<usize> {
    c.space().unmap(c.args[0], c.args[1]).map(|()| 0)
}

pub fn protect(c: &Call) -> Result<usize> {
    let prot = prot(c.args[2])?;
    if c.args[0] >= USER_END {
        return Err(Errno::EINVAL);
    }
    c.space().protect(c.args[0], c.args[1], prot).map(|()| 0)
}
