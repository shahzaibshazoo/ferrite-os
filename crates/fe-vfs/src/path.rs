//! Rules for paths and names.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use fe_abi::fs::{NAME_MAX, PATH_MAX};
use fe_abi::{Errno, Result};

/// How many symbolic links one path may lead through.
pub const SYMLINK_MAX: u32 = 16;

/// The rules for one name inside a directory, for file system implementations.
///
/// EINVAL for an empty name, ".", "..", or a name with '/' or a zero byte.
/// ENAMETOOLONG for more than `NAME_MAX` bytes.
pub fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.bytes().any(|b| b == b'/' || b == 0) {
        return Err(Errno::EINVAL);
    }
    if name.len() > NAME_MAX {
        return Err(Errno::ENAMETOOLONG);
    }
    Ok(())
}

/// The rules for a whole path as a program hands it in.
pub(crate) fn check_path(path: &str) -> Result<()> {
    if path.is_empty() {
        return Err(Errno::ENOENT);
    }
    if path.len() > PATH_MAX {
        return Err(Errno::ENAMETOOLONG);
    }
    if path.bytes().any(|b| b == 0) {
        return Err(Errno::EINVAL);
    }
    Ok(())
}

/// Puts the components of `path` on the stack so that the first one is popped first.
pub(crate) fn push_components(stack: &mut Vec<String>, path: &str) {
    for part in path.rsplit('/').filter(|p| !p.is_empty()) {
        stack.push(part.to_string());
    }
}

/// A trailing slash asks for a directory. The root alone does not count.
pub(crate) fn wants_directory(path: &str) -> bool {
    path.ends_with('/') && path.bytes().any(|b| b != b'/')
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn components_come_out_in_order() {
        let mut stack = vec!["rest".to_string()];
        push_components(&mut stack, "//a///b/./c/");
        let order: Vec<String> = core::iter::from_fn(|| stack.pop()).collect();
        assert_eq!(order, ["a", "b", ".", "c", "rest"]);
        assert!(wants_directory("a/") && !wants_directory("/") && !wants_directory("///"));
    }

    #[test]
    fn names_are_checked() {
        for bad in ["", ".", "..", "a/b", "a\0"] {
            assert_eq!(check_name(bad), Err(Errno::EINVAL), "{bad:?}");
        }
        assert_eq!(check_name(&"x".repeat(NAME_MAX)), Ok(()));
        assert_eq!(
            check_name(&"x".repeat(NAME_MAX + 1)),
            Err(Errno::ENAMETOOLONG)
        );
        assert_eq!(check_name("..."), Ok(()));
    }
}
