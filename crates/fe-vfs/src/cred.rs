//! Who is asking, and what that person may do.

use alloc::vec::Vec;
use core::ops::BitOr;
use fe_abi::fs::{FileType, Stat};
use fe_abi::{Errno, Result};

/// The identity a file system call runs with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cred {
    /// User id, 0 is root.
    pub uid: u32,
    /// Primary group.
    pub gid: u32,
    /// Further groups the user belongs to.
    pub groups: Vec<u32>,
}

impl Cred {
    /// A user with a primary group and no further groups.
    pub fn new(uid: u32, gid: u32) -> Cred {
        Cred {
            uid,
            gid,
            groups: Vec::new(),
        }
    }

    /// The superuser.
    pub fn root() -> Cred {
        Cred::new(0, 0)
    }

    /// Permission checks do not apply to root.
    pub fn is_root(&self) -> bool {
        self.uid == 0
    }

    /// True for the primary group and every further group.
    pub fn in_group(&self, gid: u32) -> bool {
        self.gid == gid || self.groups.contains(&gid)
    }
}

/// A set of the three permissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access(u32);

impl Access {
    /// Nothing, only that the file is there.
    pub const NONE: Access = Access(0);
    /// Read a file or list a directory.
    pub const READ: Access = Access(4);
    /// Change a file or the entries of a directory.
    pub const WRITE: Access = Access(2);
    /// Run a file or pass through a directory.
    pub const EXEC: Access = Access(1);

    /// True when every permission in `other` is also in `self`.
    pub fn contains(self, other: Access) -> bool {
        self.0 & other.0 == other.0
    }
}

impl BitOr for Access {
    type Output = Access;
    fn bitor(self, other: Access) -> Access {
        Access(self.0 | other.0)
    }
}

/// The permission bits of `stat` applied to `cred`, with EACCES as the refusal.
///
/// Only one of the three classes counts: an owner who has no right in the
/// owner bits does not get it from the group or other bits. Root may do
/// everything, except run a file that nobody may run.
pub fn permission(stat: &Stat, cred: &Cred, want: Access) -> Result<()> {
    if cred.is_root() {
        let runs_nothing = stat.kind != FileType::Dir && stat.mode & 0o111 == 0;
        return if want.contains(Access::EXEC) && runs_nothing {
            Err(Errno::EACCES)
        } else {
            Ok(())
        };
    }
    let shift = if cred.uid == stat.uid {
        6
    } else if cred.in_group(stat.gid) {
        3
    } else {
        0
    };
    if (stat.mode >> shift) & want.0 == want.0 {
        Ok(())
    } else {
        Err(Errno::EACCES)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stat(mode: u32, uid: u32, gid: u32, kind: FileType) -> Stat {
        Stat {
            mode,
            uid,
            gid,
            kind,
            ..Stat::default()
        }
    }

    #[test]
    fn only_the_first_matching_class_counts() {
        let st = stat(0o077, 10, 20, FileType::File);
        assert_eq!(
            permission(&st, &Cred::new(10, 20), Access::READ),
            Err(Errno::EACCES)
        );
        assert_eq!(permission(&st, &Cred::new(11, 20), Access::READ), Ok(()));
        let st = stat(0o707, 10, 20, FileType::File);
        assert_eq!(
            permission(&st, &Cred::new(11, 20), Access::READ),
            Err(Errno::EACCES)
        );
        assert_eq!(permission(&st, &Cred::new(11, 21), Access::WRITE), Ok(()));
    }

    #[test]
    fn further_groups_count() {
        let st = stat(0o060, 10, 44, FileType::File);
        let mut cred = Cred::new(11, 11);
        assert!(permission(&st, &cred, Access::READ | Access::WRITE).is_err());
        cred.groups.push(44);
        assert!(permission(&st, &cred, Access::READ | Access::WRITE).is_ok());
        assert!(permission(&st, &cred, Access::EXEC).is_err());
    }

    #[test]
    fn root_still_needs_an_execute_bit_on_files() {
        let root = Cred::root();
        let file = stat(0o600, 5, 5, FileType::File);
        assert!(permission(&file, &root, Access::READ | Access::WRITE).is_ok());
        assert!(permission(&file, &root, Access::EXEC).is_err());
        let program = stat(0o001, 5, 5, FileType::File);
        assert!(permission(&program, &root, Access::EXEC).is_ok());
        let dir = stat(0, 5, 5, FileType::Dir);
        assert!(permission(&dir, &root, Access::EXEC).is_ok());
    }
}
