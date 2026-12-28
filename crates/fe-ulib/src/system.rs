//! The machine: memory and processors, processes, the kernel log, its name and
//! power.

use alloc::string::String;
use alloc::vec::Vec;

pub use crate::abi::process::{ProcInfo, ProcState};
pub use crate::abi::sys::{GID_ADMIN, GID_VIDEO, SysInfo};
pub use crate::rand;

use crate::abi::sys::{POWER_HALT, POWER_OFF, POWER_REBOOT, text};
use crate::{Errno, Result, back};

/// The kernel log is cut off here if it is longer.
const LOG_MAX: usize = 4 * 1024 * 1024;

/// Memory, processors, load and temperature.
pub fn info() -> Result<SysInfo> {
    back::sysinfo()
}

/// Every process. The name of each is in a zero padded field, see
/// [`abi::sys::text`](crate::abi::sys::text).
pub fn processes() -> Result<Vec<ProcInfo>> {
    back::proc_list()
}

/// The messages of the kernel. Needs rights to read them on the laptop.
pub fn kernel_log() -> Result<String> {
    let mut log = Vec::new();
    let mut chunk = alloc::vec![0; 64 * 1024];
    while log.len() < LOG_MAX {
        match back::klog_read(&mut chunk, log.len() as u64)? {
            0 => break,
            n => log.extend_from_slice(&chunk[..n]),
        }
    }
    // A cut in the middle of a character, or bytes from a driver, must not
    // make the whole log unreadable.
    Ok(String::from_utf8_lossy(&log).into_owned())
}

/// What the system calls itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Uname {
    /// The name of the system.
    pub sysname: String,
    /// The name of this machine.
    pub hostname: String,
    /// The version number.
    pub release: String,
    /// The build.
    pub version: String,
    /// The processor architecture.
    pub machine: String,
}

/// Name, version and architecture.
pub fn uname() -> Result<Uname> {
    let raw = back::uname()?;
    Ok(Uname {
        sysname: text(&raw.sysname).into(),
        hostname: text(&raw.hostname).into(),
        release: text(&raw.release).into(),
        version: text(&raw.version).into(),
        machine: text(&raw.machine).into(),
    })
}

/// The name of this machine.
pub fn hostname() -> Result<String> {
    uname().map(|u| u.hostname)
}

/// Change the name of the machine: 1 to 63 letters, digits, `-` or `.`. Root
/// only, and refused on the laptop.
pub fn set_hostname(name: &str) -> Result<()> {
    let ok = (1..=63).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    if !ok {
        return Err(Errno::EINVAL);
    }
    back::sethostname(name)
}

/// What [`power`] can do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Power {
    /// Switch off.
    Off,
    /// Start again.
    Reboot,
    /// Stop all processors and keep the power on.
    Halt,
}

/// Write everything to disk, then switch off, restart or halt. Root only, and
/// refused on the laptop. Returns only on failure.
pub fn power(what: Power) -> Result<()> {
    let mode = match what {
        Power::Off => POWER_OFF,
        Power::Reboot => POWER_REBOOT,
        Power::Halt => POWER_HALT,
    };
    back::sync()?;
    back::power(mode)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_this_machine() {
        let i = info().unwrap();
        assert!(i.mem_total >= i.mem_free && i.mem_free > 0);
        assert!(i.cpus >= 1 && i.threads >= 1 && i.processes >= 1);
        assert!(i.uptime_ns > 0);
        let u = uname().unwrap();
        assert!(!u.sysname.is_empty() && !u.machine.is_empty());
        assert_eq!(hostname().unwrap(), u.hostname);
    }

    #[test]
    fn lists_this_process() {
        let me = crate::process::id() as i32;
        let all = processes().unwrap();
        let mine = all.iter().find(|p| p.pid == me).expect("not listed");
        assert_eq!(mine.uid, crate::process::getuid());
        assert_eq!(mine.ppid, crate::process::parent_id() as i32);
        assert!(mine.threads >= 1 && mine.mem_bytes > 0);
        assert!(!text(&mine.name).is_empty());
    }

    #[test]
    fn the_laptop_is_left_alone() {
        assert_eq!(set_hostname("x"), Err(Errno::EPERM));
        assert_eq!(set_hostname("bad name"), Err(Errno::EINVAL));
        assert_eq!(set_hostname(""), Err(Errno::EINVAL));
        // `power` is not tried: a mistake in the back end would switch the
        // machine off. It is a single line that returns EPERM.
    }
}
