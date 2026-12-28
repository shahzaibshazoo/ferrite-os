//! A temporary directory for tests.

use alloc::string::String;
use fe_ulib::prelude::*;
use fe_ulib::{fs, path, rand};

/// Whether `dir` (or its nearest existing ancestor) and every ancestor up to
/// `/` grant world execute permission (`0o001`), so non-root UIDs can traverse
/// into test roots created underneath.
fn ancestors_traversable(dir: &str) -> bool {
    let abs = if path::is_absolute(dir) {
        String::from(dir)
    } else {
        let Ok(cwd) = std::env::current_dir() else {
            return false;
        };
        path::join(&cwd.to_string_lossy(), dir)
    };
    let mut probe = abs.as_str();
    while !fs::exists(probe) {
        match path::parent(probe) {
            Some(up) if !up.is_empty() && up != probe => probe = up,
            _ => return false,
        }
    }
    let Ok(canonical) = fs::canonicalize(probe) else {
        return false;
    };
    let mut cur = canonical.as_str();
    loop {
        let Ok(meta) = fs::metadata(cur) else {
            return false;
        };
        if !meta.is_dir() || meta.mode() & 0o001 == 0 {
            return false;
        }
        match path::parent(cur) {
            Some(up) if !up.is_empty() && up != cur => cur = up,
            _ => return true,
        }
    }
}

pub struct TestDir(String);

impl TestDir {
    pub fn new(name: &str) -> TestDir {
        let candidate = std::env::var("CARGO_TARGET_DIR")
            .ok()
            .map(|t| format!("{t}/tmp"))
            .filter(|p| ancestors_traversable(p));
        let base = candidate.unwrap_or_else(|| std::env::temp_dir().to_string_lossy().into_owned());
        let dir = format!("{base}/fe-users-{name}-{:016x}", rand::u64());
        fs::create_dir_all(&dir).unwrap();
        TestDir(dir)
    }

    pub fn path(&self, name: &str) -> String {
        format!("{}/{name}", self.0)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
