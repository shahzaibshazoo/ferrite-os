//! A temporary directory for tests.

use alloc::string::String;
use fe_ulib::prelude::*;
use fe_ulib::{fs, rand};

pub struct TestDir(String);

impl TestDir {
    pub fn new(name: &str) -> TestDir {
        let base = std::env::var("CARGO_TARGET_DIR").map_or_else(
            |_| std::env::temp_dir().to_string_lossy().into_owned(),
            |t| format!("{t}/tmp"),
        );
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
