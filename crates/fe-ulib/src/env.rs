//! Arguments, environment variables and the working directory.
//!
//! The variables are a copy taken at the first use. Changing them affects this
//! program and the children it starts through [`Command`](crate::process::Command).

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use crate::sync::{Mutex, MutexGuard};
use crate::{Errno, Result, back};

/// The arguments, the first being the name the program was started with.
pub type Args = alloc::vec::IntoIter<String>;
/// The variables as name and value, sorted by name.
pub type Vars = alloc::vec::IntoIter<(String, String)>;

/// The arguments of the program.
pub fn args() -> Args {
    back::args().into_iter()
}

/// The last part of the first argument, for messages such as `name: reason`.
pub fn program_name() -> String {
    let first = args().next().unwrap_or_default();
    crate::path::file_name(&first).unwrap_or("program").into()
}

static VARS: Mutex<Option<BTreeMap<String, String>>> = Mutex::new(None);

fn with_vars<T>(f: impl FnOnce(&mut BTreeMap<String, String>) -> T) -> T {
    let mut guard: MutexGuard<'_, _> = VARS.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(|| back::initial_env().into_iter().collect()))
}

/// The value of a variable, `ENOENT` if it is not set.
pub fn var(name: &str) -> Result<String> {
    with_vars(|v| v.get(name).cloned()).ok_or(Errno::ENOENT)
}

/// All variables.
pub fn vars() -> Vars {
    with_vars(|v| {
        v.iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect::<Vec<_>>()
    })
    .into_iter()
}

/// Set a variable. A name that is empty or contains `=` or NUL, and a value
/// that contains NUL, cannot be passed to a program and are ignored.
pub fn set_var(name: &str, value: &str) {
    if valid_name(name) && !value.contains('\0') {
        with_vars(|v| v.insert(name.into(), value.into()));
    }
}

/// Remove a variable.
pub fn remove_var(name: &str) {
    with_vars(|v| v.remove(name));
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['=', '\0'])
}

/// The working directory.
pub fn current_dir() -> Result<String> {
    back::getcwd()
}

/// Change the working directory.
pub fn set_current_dir(path: &str) -> Result<()> {
    back::chdir(path)
}

/// The home directory named by `HOME`.
pub fn home_dir() -> Option<String> {
    var("HOME").ok().filter(|h| !h.is_empty())
}

/// The directory for temporary files.
pub fn temp_dir() -> String {
    var("TMPDIR")
        .ok()
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/tmp".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables_are_kept_per_program() {
        set_var("ULIB_TEST", "one");
        assert_eq!(var("ULIB_TEST").as_deref(), Ok("one"));
        assert!(vars().any(|(k, v)| k == "ULIB_TEST" && v == "one"));
        set_var("ULIB_TEST", "two");
        assert_eq!(var("ULIB_TEST").as_deref(), Ok("two"));
        remove_var("ULIB_TEST");
        assert_eq!(var("ULIB_TEST"), Err(Errno::ENOENT));
        set_var("a=b", "x");
        set_var("", "x");
        assert!(!vars().any(|(k, _)| k.is_empty() || k.contains('=')));
    }

    #[test]
    fn startup_values_are_there() {
        assert!(args().next().is_some());
        assert!(!program_name().is_empty() && !program_name().contains('/'));
        // Cargo sets this for every test.
        assert!(var("CARGO_MANIFEST_DIR").is_ok());
    }
}
