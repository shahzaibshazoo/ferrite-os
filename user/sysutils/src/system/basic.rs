//! `uptime`, `free`, `uname` and `hostname`.

use fe_ulib::prelude::*;
use fe_ulib::sys::{self, SysInfo};
use fe_ulib::{fs, net};
use fe_util::args::Command;
use fe_util::config::Config;
use fe_util::text::size::human_size;

use crate::common::{self, Table};

/// Time since start as `uptime` writes it: `2 days, 3:04`, `3:04` or `4 min`.
pub fn uptime_text(seconds: u64) -> String {
    let days = seconds / 86_400;
    let (hours, minutes) = (seconds / 3600 % 24, seconds / 60 % 60);
    let rest = if hours > 0 {
        format!("{hours}:{minutes:02}")
    } else {
        format!("{minutes} min")
    };
    match days {
        0 => rest,
        1 => format!("1 day, {rest}"),
        _ => format!("{days} days, {rest}"),
    }
}

/// `up 2 days, 3 hours, 4 minutes`.
pub fn uptime_words(seconds: u64) -> String {
    let parts = [
        (seconds / 86_400, "day"),
        (seconds / 3600 % 24, "hour"),
        (seconds / 60 % 60, "minute"),
    ];
    let words: Vec<String> = parts
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, unit)| format!("{n} {unit}{}", if *n == 1 { "" } else { "s" }))
        .collect();
    if words.is_empty() {
        "up less than a minute".into()
    } else {
        format!("up {}", words.join(", "))
    }
}

pub fn uptime(args: &[String]) -> i32 {
    let command = Command::new("uptime")
        .about("Show the time, how long the system has been up and its load.")
        .flag('p', "pretty", "Only the time since start, in words")
        .flag('s', "since", "Only the moment of the start");
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let info = match sys::info() {
        Ok(i) => i,
        Err(e) => return common::fail("uptime", "cannot read the system", e),
    };
    let seconds = info.uptime_ns / 1_000_000_000;
    let zone = common::timezone();
    if m.flag("since") {
        let start = common::now_ns().saturating_sub(info.uptime_ns as i64);
        println!("{}", common::local_time(&zone, start, "%F %T"));
    } else if m.flag("pretty") {
        println!("{}", uptime_words(seconds));
    } else {
        let load = info.load.map(|v| format!("{}.{:02}", v / 100, v % 100));
        println!(
            " {}  up {},  load average: {}",
            common::local_time(&zone, common::now_ns(), "%H:%M:%S"),
            uptime_text(seconds),
            load.join(", ")
        );
    }
    0
}

/// The rows of `free`.
fn memory_table(info: &SysInfo, amount: &dyn Fn(u64) -> String) -> Table {
    let used = info.mem_total.saturating_sub(info.mem_free);
    let mut table = Table::new(&[false, true, true, true, true]);
    table.row(["", "total", "used", "free", "kernel"]);
    table.row([
        "Mem:".to_string(),
        amount(info.mem_total),
        amount(used),
        amount(info.mem_free),
        amount(info.mem_kernel),
    ]);
    table
}

pub fn free(args: &[String]) -> i32 {
    let command = Command::new("free")
        .about("Show how much memory is in use. Sizes are in KiB unless an option says otherwise.")
        .flag('b', "bytes", "Bytes")
        .flag('k', "kibi", "KiB")
        .flag('m', "mebi", "MiB")
        .flag('g', "gibi", "GiB")
        .flag('h', "human", "The unit that suits each number")
        .option('s', "seconds", "N", "Repeat every N seconds")
        .option('c', "count", "N", "Stop after N reports");
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let (every, count) = match (m.parsed::<u64>("seconds"), m.parsed::<u64>("count")) {
        (Ok(s), Ok(c)) => (s, c),
        (Err(e), _) | (_, Err(e)) => return common::usage("free", e),
    };
    if every == Some(0) {
        return common::usage("free", "the interval must be at least a second");
    }
    let unit = m.last_of(&["bytes", "kibi", "mebi", "gibi", "human"]);
    let amount = move |n: u64| match unit {
        Some("human") => human_size(n),
        Some("bytes") => n.to_string(),
        Some("mebi") => (n >> 20).to_string(),
        Some("gibi") => (n >> 30).to_string(),
        _ => (n >> 10).to_string(),
    };
    let total = count.unwrap_or(if every.is_some() { u64::MAX } else { 1 });
    for n in 0..total {
        if n > 0 {
            println!();
        }
        match sys::info() {
            Ok(info) => memory_table(&info, &amount).print(),
            Err(e) => return common::fail("free", "cannot read the system", e),
        }
        if n + 1 < total {
            let _ = fe_ulib::io::Write::flush(&mut fe_ulib::io::stdout());
            fe_ulib::thread::sleep(Duration::from_secs(every.unwrap_or(1)));
        }
    }
    0
}

pub fn uname(args: &[String]) -> i32 {
    let command = Command::new("uname")
        .about("Print facts about the system. Without options, the system name.")
        .flag('a', "all", "Everything below")
        .flag('s', "kernel-name", "Name of the system")
        .flag('n', "nodename", "Name of this machine")
        .flag('r', "kernel-release", "Release of the kernel")
        .flag('v', "kernel-version", "Version of the kernel")
        .flag('m', "machine", "Processor architecture")
        .flag('p', "processor", "The same as -m")
        .flag('o', "operating-system", "Name of the operating system");
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let u = match sys::uname() {
        Ok(u) => u,
        Err(e) => return common::fail("uname", "cannot read the system", e),
    };
    let all = m.flag("all");
    let mut parts = Vec::new();
    for (flag, value) in [
        ("kernel-name", &u.sysname),
        ("nodename", &u.hostname),
        ("kernel-release", &u.release),
        ("kernel-version", &u.version),
        ("machine", &u.machine),
    ] {
        if all || m.flag(flag) {
            parts.push(common::sanitize(value));
        }
    }
    if !all && m.flag("processor") {
        parts.push(common::sanitize(&u.machine));
    }
    if all || m.flag("operating-system") {
        parts.push(common::sanitize(&u.sysname));
    }
    if parts.is_empty() {
        parts.push(common::sanitize(&u.sysname));
    }
    println!("{}", parts.join(" "));
    0
}

/// Put the name into the text of `/etc/ferrite.conf`, keeping the rest.
fn with_hostname(text: &str, name: &str) -> Option<String> {
    let mut config = Config::parse(text);
    config.set("hostname", name).ok()?;
    Some(config.to_string())
}

pub fn hostname(args: &[String]) -> i32 {
    let command = Command::new("hostname")
        .about("Print the name of this machine, or set it.")
        .flag('s', "short", "Only the part before the first dot")
        .flag('I', "all-ip-addresses", "Print the addresses instead")
        .flag(None, "save", "Also keep the new name in /etc/ferrite.conf")
        .positional("NAME", "New name (root only)", 0, 1);
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    if m.flag("all-ip-addresses") {
        let list = match net::interfaces() {
            Ok(l) => l,
            Err(e) => return common::fail("hostname", "cannot list addresses", e),
        };
        let addresses: Vec<String> = list
            .iter()
            .filter(|i| i.flags & net::NETIF_LOOPBACK == 0 && i.ip != [0; 4])
            .map(|i| net::Ipv4Addr::from(i.ip).to_string())
            .collect();
        println!("{}", addresses.join(" "));
        return 0;
    }
    if let Some(name) = m.positional(0) {
        if let Err(e) = sys::set_hostname(name) {
            return common::fail("hostname", name, e);
        }
        if m.flag("save") {
            const CONF: &str = "/etc/ferrite.conf";
            let text = match fs::read_to_string(CONF) {
                Ok(t) => t,
                Err(fe_ulib::Errno::ENOENT) => String::new(),
                Err(e) => return common::fail("hostname", CONF, e),
            };
            let Some(new) = with_hostname(&text, name) else {
                return common::fail("hostname", name, fe_ulib::Errno::EINVAL);
            };
            if let Err(e) = fs::write_atomic(CONF, new) {
                return common::fail("hostname", CONF, e);
            }
        }
        return 0;
    }
    match sys::hostname() {
        Ok(name) => {
            let name = common::sanitize(&name);
            if m.flag("short") {
                println!("{}", name.split('.').next().unwrap_or(""));
            } else {
                println!("{name}");
            }
            0
        }
        Err(e) => common::fail("hostname", "cannot read the name", e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_since_start() {
        assert_eq!(uptime_text(59), "0 min");
        assert_eq!(uptime_text(3600 + 4 * 60), "1:04");
        assert_eq!(uptime_text(86_400 + 60), "1 day, 1 min");
        assert_eq!(uptime_text(3 * 86_400 + 7200), "3 days, 2:00");
        assert_eq!(uptime_words(30), "up less than a minute");
        assert_eq!(uptime_words(90_120), "up 1 day, 1 hour, 2 minutes");
    }

    #[test]
    fn memory_rows_add_up() {
        let info = SysInfo {
            mem_total: 4 << 30,
            mem_free: 3 << 30,
            mem_kernel: 100 << 20,
            ..SysInfo::default()
        };
        let lines = memory_table(&info, &|n| (n >> 20).to_string()).lines();
        let fields: Vec<&str> = lines[1].split_whitespace().collect();
        assert_eq!(fields, ["Mem:", "4096", "1024", "3072", "100"]);
    }

    #[test]
    fn saving_the_name_keeps_the_rest_of_the_file() {
        let new = with_hostname("# machine\ntimezone = UTC\nhostname = old\n", "new").unwrap();
        assert_eq!(new, "# machine\ntimezone = UTC\nhostname = new\n");
    }
}
