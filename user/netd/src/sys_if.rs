//! System interface abstraction for `netd`.
//!
//! All kernel, filesystem, clock and process interactions go through
//! [`NetSystem`] so every state machine and daemon workflow can be tested
//! deterministically on the host without root privileges or touching `/etc`.

use core::net::Ipv4Addr;

use fe_ulib::abi::process::ProcInfo;
use fe_ulib::net::{self, NetConfig, NetIf, SocketInfo};
use fe_ulib::prelude::*;
use fe_ulib::sys::{self, GID_ADMIN};
use fe_ulib::time::{Instant, SystemTime};
use fe_ulib::{Errno, fs, rand};

/// Operating system services used by `netd`.
pub trait NetSystem {
    /// List all network interfaces and their current addresses and flags.
    fn interfaces(&self) -> Result<Vec<NetIf>, Errno>;
    /// Apply automatic or fixed IPv4 configuration to an interface.
    fn configure(&mut self, config: &NetConfig) -> Result<(), Errno>;
    /// List active sockets on the machine.
    fn socket_list(&self) -> Result<Vec<SocketInfo>, Errno>;
    /// List active processes on the machine.
    fn processes(&self) -> Result<Vec<ProcInfo>, Errno>;
    /// Read the current system hostname.
    fn hostname(&self) -> Result<String, Errno>;
    /// Change the system hostname (root only).
    fn set_hostname(&mut self, name: &str) -> Result<(), Errno>;
    /// Resolve a hostname to IPv4 addresses via the system resolver.
    fn lookup_host(&self, name: &str) -> Result<Vec<Ipv4Addr>, Errno>;
    /// Monotonic clock reading in nanoseconds.
    fn monotonic_ns(&self) -> u64;
    /// Realtime wall clock reading in nanoseconds since the Unix epoch.
    fn realtime_ns(&self) -> i64;
    /// Set the system wall clock in nanoseconds since the Unix epoch.
    fn set_realtime_ns(&mut self, ns: i64) -> Result<(), Errno>;
    /// Read a UTF-8 text file.
    fn read_to_string(&self, path: &str) -> Result<String, Errno>;
    /// Atomically replace a file via temporary file, fsync and rename.
    fn write_atomic(&mut self, path: &str, data: &[u8]) -> Result<(), Errno>;
    /// Generate a 64-bit random number.
    fn random_u64(&mut self) -> u64;
    /// True if `uid` is root or a member of the `admin` group.
    fn is_admin_uid(&self, uid: u32) -> bool {
        if uid == 0 {
            return true;
        }
        let passwd = self.read_to_string("/etc/passwd").unwrap_or_default();
        let group = self.read_to_string("/etc/group").unwrap_or_default();
        uid_is_admin_in_files(uid, &passwd, &group)
    }
}

/// Check whether `uid` is root, has primary group `GID_ADMIN`, or is listed in
/// the `admin` / `GID_ADMIN` entry of `/etc/group`.
pub fn uid_is_admin_in_files(uid: u32, passwd: &str, group: &str) -> bool {
    if uid == 0 {
        return true;
    }
    let mut username: Option<&str> = None;
    for line in passwd.lines() {
        let mut fields = line.split(':');
        let (Some(name), Some(_pw), Some(u_str), Some(g_str)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if u_str.parse::<u32>().ok() == Some(uid) {
            if g_str.parse::<u32>().ok() == Some(GID_ADMIN) {
                return true;
            }
            username = Some(name);
            break;
        }
    }
    let Some(user) = username else {
        return false;
    };
    for line in group.lines() {
        let mut fields = line.split(':');
        let (Some(gname), Some(_pw), Some(gid_str), Some(members)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if gname == "admin" || gid_str.parse::<u32>().ok() == Some(GID_ADMIN) {
            if members.split(',').any(|m| m.trim() == user) {
                return true;
            }
        }
    }
    false
}

/// Production [`NetSystem`] backed by `fe-ulib`.
#[derive(Debug, Default)]
pub struct RealSystem {
    boot: Option<Instant>,
}

impl RealSystem {
    /// Create a new handle to the real OS environment.
    pub fn new() -> Self {
        Self {
            boot: Some(Instant::now()),
        }
    }
}

impl NetSystem for RealSystem {
    fn interfaces(&self) -> Result<Vec<NetIf>, Errno> {
        net::interfaces()
    }

    fn configure(&mut self, config: &NetConfig) -> Result<(), Errno> {
        net::configure(config)
    }

    fn socket_list(&self) -> Result<Vec<SocketInfo>, Errno> {
        net::socket_list()
    }

    fn processes(&self) -> Result<Vec<ProcInfo>, Errno> {
        sys::processes()
    }

    fn hostname(&self) -> Result<String, Errno> {
        sys::hostname()
    }

    fn set_hostname(&mut self, name: &str) -> Result<(), Errno> {
        sys::set_hostname(name)
    }

    fn lookup_host(&self, name: &str) -> Result<Vec<Ipv4Addr>, Errno> {
        net::lookup_host(name)
    }

    fn monotonic_ns(&self) -> u64 {
        let origin = self.boot.unwrap_or_else(Instant::now);
        u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    fn realtime_ns(&self) -> i64 {
        SystemTime::now().unix_nanos()
    }

    fn set_realtime_ns(&mut self, ns: i64) -> Result<(), Errno> {
        SystemTime::set(SystemTime::from_unix_nanos(ns))
    }

    fn read_to_string(&self, path: &str) -> Result<String, Errno> {
        fs::read_to_string(path)
    }

    fn write_atomic(&mut self, path: &str, data: &[u8]) -> Result<(), Errno> {
        fs::write_atomic(path, data)
    }

    fn random_u64(&mut self) -> u64 {
        rand::u64()
    }
}

#[cfg(test)]
pub mod mock {
    //! Deterministic in-memory [`NetSystem`] for unit and integration tests.

    use core::net::Ipv4Addr;
    use fe_ulib::collections::BTreeMap;

    use fe_ulib::Errno;
    use fe_ulib::abi::process::ProcInfo;
    use fe_ulib::net::{NetConfig, NetIf, SocketInfo};
    use fe_ulib::prelude::*;

    use super::NetSystem;

    /// Deterministic fake system layer for tests.
    #[derive(Clone, Debug)]
    pub struct MockSystem {
        /// Interfaces returned by `interfaces()`.
        pub ifaces: Vec<NetIf>,
        /// History of `configure()` calls.
        pub configured: Vec<NetConfig>,
        /// Optional error to return from `configure()`.
        pub configure_err: Option<Errno>,
        /// Active sockets returned by `socket_list()`.
        pub sockets: Vec<SocketInfo>,
        /// Active processes returned by `processes()`.
        pub procs: Vec<ProcInfo>,
        /// Current hostname.
        pub host: String,
        /// DNS lookup overrides.
        pub dns_map: BTreeMap<String, Vec<Ipv4Addr>>,
        /// Monotonic clock in nanoseconds.
        pub mono_ns: u64,
        /// Realtime clock in nanoseconds since 1970.
        pub real_ns: i64,
        /// History of `set_realtime_ns()` calls.
        pub clock_sets: Vec<i64>,
        /// Optional error to return from `set_realtime_ns()`.
        pub clock_set_err: Option<Errno>,
        /// Virtual filesystem contents.
        pub files: BTreeMap<String, Vec<u8>>,
        /// Count of atomic writes per path.
        pub write_counts: BTreeMap<String, usize>,
        /// Optional error to return from `write_atomic()`.
        pub write_err: Option<Errno>,
        /// Deterministic xorshift64 state.
        pub rng_state: u64,
    }

    impl Default for MockSystem {
        fn default() -> Self {
            Self {
                ifaces: Vec::new(),
                configured: Vec::new(),
                configure_err: None,
                sockets: Vec::new(),
                procs: Vec::new(),
                host: String::from("ferrite"),
                dns_map: BTreeMap::new(),
                mono_ns: 1_000_000_000,
                // 2026-12-28 00:00:00 UTC in nanoseconds.
                real_ns: 1_798_416_000_i64 * 1_000_000_000,
                clock_sets: Vec::new(),
                clock_set_err: None,
                files: BTreeMap::new(),
                write_counts: BTreeMap::new(),
                write_err: None,
                rng_state: 0x243f_6a88_85a3_08d3,
            }
        }
    }

    impl MockSystem {
        /// Advance both monotonic and realtime clocks by `delta_ns`.
        pub fn advance_ns(&mut self, delta_ns: u64) {
            self.mono_ns = self.mono_ns.saturating_add(delta_ns);
            self.real_ns = self.real_ns.saturating_add(delta_ns as i64);
        }

        /// Advance both clocks by `secs`.
        pub fn advance_secs(&mut self, secs: u64) {
            self.advance_ns(secs.saturating_mul(1_000_000_000));
        }

        /// Helper to create a [`NetIf`] with fixed name and attributes.
        pub fn make_iface(
            name: &str,
            mac: [u8; 6],
            ip: Ipv4Addr,
            prefix: u8,
            gateway: Ipv4Addr,
            dns: [[u8; 4]; 2],
            flags: u32,
        ) -> NetIf {
            let mut n = NetIf {
                mac,
                prefix,
                ip: ip.octets(),
                gateway: gateway.octets(),
                dns,
                flags,
                link_mbps: 1000,
                ..NetIf::default()
            };
            let bytes = name.as_bytes();
            let len = bytes.len().min(n.name.len().saturating_sub(1));
            n.name[..len].copy_from_slice(&bytes[..len]);
            n
        }

        /// Helper to create a [`ProcInfo`] with a given name and pid.
        pub fn make_proc(pid: i32, name: &str) -> ProcInfo {
            let mut p = ProcInfo {
                pid,
                ..ProcInfo::default()
            };
            let bytes = name.as_bytes();
            let len = bytes.len().min(p.name.len().saturating_sub(1));
            p.name[..len].copy_from_slice(&bytes[..len]);
            p
        }
    }

    impl NetSystem for MockSystem {
        fn interfaces(&self) -> Result<Vec<NetIf>, Errno> {
            Ok(self.ifaces.clone())
        }

        fn configure(&mut self, config: &NetConfig) -> Result<(), Errno> {
            if let Some(err) = self.configure_err {
                return Err(err);
            }
            self.configured.push(*config);
            Ok(())
        }

        fn socket_list(&self) -> Result<Vec<SocketInfo>, Errno> {
            Ok(self.sockets.clone())
        }

        fn processes(&self) -> Result<Vec<ProcInfo>, Errno> {
            Ok(self.procs.clone())
        }

        fn hostname(&self) -> Result<String, Errno> {
            Ok(self.host.clone())
        }

        fn set_hostname(&mut self, name: &str) -> Result<(), Errno> {
            self.host = name.to_string();
            Ok(())
        }

        fn lookup_host(&self, name: &str) -> Result<Vec<Ipv4Addr>, Errno> {
            if let Ok(ip) = name.parse::<Ipv4Addr>() {
                return Ok(vec![ip]);
            }
            self.dns_map.get(name).cloned().ok_or(Errno::ENOENT)
        }

        fn monotonic_ns(&self) -> u64 {
            self.mono_ns
        }

        fn realtime_ns(&self) -> i64 {
            self.real_ns
        }

        fn set_realtime_ns(&mut self, ns: i64) -> Result<(), Errno> {
            if let Some(err) = self.clock_set_err {
                return Err(err);
            }
            self.real_ns = ns;
            self.clock_sets.push(ns);
            Ok(())
        }

        fn read_to_string(&self, path: &str) -> Result<String, Errno> {
            let bytes = self.files.get(path).ok_or(Errno::ENOENT)?;
            String::from_utf8(bytes.clone()).map_err(|_| Errno::EINVAL)
        }

        fn write_atomic(&mut self, path: &str, data: &[u8]) -> Result<(), Errno> {
            if let Some(err) = self.write_err {
                return Err(err);
            }
            self.files.insert(path.to_string(), data.to_vec());
            *self.write_counts.entry(path.to_string()).or_insert(0) += 1;
            Ok(())
        }

        fn random_u64(&mut self) -> u64 {
            let mut x = self.rng_state;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.rng_state = x;
            x
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admin_uid_resolution_checks_root_primary_gid_and_group_members() {
        let passwd = format!(
            "root:x:0:0::/root:/bin/sh\nalice:x:1000:1000::/home/alice:/bin/sh\nbob:x:1001:{GID_ADMIN}::/home/bob:/bin/sh\ncarol:x:1002:1002::/home/carol:/bin/sh\n"
        );
        let group = format!("root:x:0:\nadmin:x:{GID_ADMIN}:alice\nusers:x:100:alice,carol\n");
        let (passwd, group) = (passwd.as_str(), group.as_str());
        assert!(uid_is_admin_in_files(0, passwd, group));
        assert!(uid_is_admin_in_files(1000, passwd, group));
        assert!(uid_is_admin_in_files(1001, passwd, group));
        assert!(!uid_is_admin_in_files(1002, passwd, group));
        assert!(!uid_is_admin_in_files(9999, passwd, group));
    }
}
