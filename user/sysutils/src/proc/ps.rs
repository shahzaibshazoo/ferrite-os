//! `ps`: a snapshot of the processes.

use fe_ulib::prelude::*;
use fe_ulib::{process, sys};
use fe_util::args::Command;
use fe_util::text::size::human_size_short;
use fe_util::text::width::str_width;
use fe_util::tz::TimeZone;

use super::{Proc, cpu_time, list, percent, state_letter, tree};
use crate::common::{self, Accounts, Table};

/// What one column shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Field {
    Pid,
    Ppid,
    Pgid,
    Sid,
    Uid,
    User,
    Gid,
    Group,
    Nice,
    State,
    Name,
    Time,
    Elapsed,
    Cpu,
    CpuWhole,
    Mem,
    Rss,
    Threads,
    Core,
    Start,
}

/// Names accepted by `-o` and `--sort`, with the heading and alignment.
const FIELDS: &[(&[&str], Field, &str, bool)] = &[
    (&["pid"], Field::Pid, "PID", true),
    (&["ppid"], Field::Ppid, "PPID", true),
    (&["pgid", "pgrp"], Field::Pgid, "PGID", true),
    (&["sid", "sess"], Field::Sid, "SID", true),
    (&["uid"], Field::Uid, "UID", true),
    (&["user", "uname"], Field::User, "USER", false),
    (&["gid"], Field::Gid, "GID", true),
    (&["group"], Field::Group, "GROUP", false),
    (&["ni", "nice"], Field::Nice, "NI", true),
    (&["stat", "state", "s"], Field::State, "STAT", false),
    (
        &["comm", "cmd", "args", "name", "command"],
        Field::Name,
        "COMMAND",
        false,
    ),
    (&["time", "cputime"], Field::Time, "TIME", true),
    (&["etime", "elapsed"], Field::Elapsed, "ELAPSED", true),
    (&["pcpu", "%cpu", "cpu"], Field::Cpu, "%CPU", true),
    (&["c"], Field::CpuWhole, "C", true),
    (&["pmem", "%mem"], Field::Mem, "%MEM", true),
    (&["rss", "mem"], Field::Rss, "RSS", true),
    (
        &["nlwp", "thcount", "threads"],
        Field::Threads,
        "NLWP",
        true,
    ),
    (&["psr"], Field::Core, "PSR", true),
    (&["stime", "start"], Field::Start, "START", true),
];

fn field(name: &str) -> Option<(Field, &'static str, bool)> {
    FIELDS
        .iter()
        .find(|(names, ..)| names.iter().any(|n| n.eq_ignore_ascii_case(name)))
        .map(|&(_, f, head, right)| (f, head, right))
}

#[derive(Debug)]
struct Column {
    field: Field,
    head: String,
    right: bool,
}

fn column(name: &str) -> Option<Column> {
    field(name).map(|(field, head, right)| Column {
        field,
        head: head.into(),
        right,
    })
}

fn columns_of(names: &[(&str, &str)]) -> Vec<Column> {
    names
        .iter()
        .filter_map(|&(name, head)| {
            column(name).map(|mut c| {
                c.head = head.into();
                c
            })
        })
        .collect()
}

/// Read a `-o` list such as `pid,user=WHO,comm`. A heading given with `=` runs
/// to the end of the argument.
fn parse_format(text: &str, out: &mut Vec<Column>) -> Result<(), String> {
    let mut rest = text;
    while !rest.is_empty() {
        let end = rest.find([',', ' ', '=']).unwrap_or(rest.len());
        let (name, after) = rest.split_at(end);
        rest = after.get(1..).unwrap_or("");
        if name.is_empty() {
            continue;
        }
        let mut c =
            column(name).ok_or_else(|| format!("unknown column '{}'", common::sanitize(name)))?;
        if after.starts_with('=') {
            c.head = common::sanitize(rest);
            rest = "";
        }
        out.push(c);
    }
    Ok(())
}

struct Context {
    accounts: Accounts,
    zone: TimeZone,
    uptime_ns: u64,
    mem_total: u64,
    now_ns: i64,
}

impl Context {
    fn start_time(&self, p: &Proc) -> i64 {
        let age = self.uptime_ns.saturating_sub(p.start_ns);
        self.now_ns
            .saturating_sub(i64::try_from(age).unwrap_or(i64::MAX))
    }

    fn cell(&self, p: &Proc, field: Field) -> String {
        match field {
            Field::Pid => p.pid.to_string(),
            Field::Ppid => p.ppid.to_string(),
            Field::Pgid => p.pgid.to_string(),
            Field::Sid => p.sid.to_string(),
            Field::Uid => p.uid.to_string(),
            Field::User => self.accounts.user(p.uid),
            Field::Gid => p.gid.to_string(),
            Field::Group => self.accounts.group(p.gid),
            Field::Nice => p.nice.to_string(),
            Field::State => state_letter(p.state).to_string(),
            Field::Name => p.name.clone(),
            Field::Time => cpu_time(p.cpu_ns),
            Field::Elapsed => cpu_time(self.uptime_ns.saturating_sub(p.start_ns)),
            Field::Cpu => format!("{:.1}", p.lifetime_cpu(self.uptime_ns)),
            Field::CpuWhole => format!("{:.0}", p.lifetime_cpu(self.uptime_ns)),
            Field::Mem => format!("{:.1}", percent(p.mem, self.mem_total)),
            Field::Rss => human_size_short(p.mem),
            Field::Threads => p.threads.to_string(),
            Field::Core => p.cpu.to_string(),
            Field::Start => {
                let start = self.start_time(p);
                let day = |ns| common::local_time(&self.zone, ns, "%Y%m%d");
                let pattern = if day(start) == day(self.now_ns) {
                    "%H:%M"
                } else {
                    "%b%d"
                };
                common::local_time(&self.zone, start, pattern)
            }
        }
    }
}

/// The order of two processes by a column, smallest first.
fn compare(context: &Context, field: Field, a: &Proc, b: &Proc) -> core::cmp::Ordering {
    match field {
        Field::Pid => a.pid.cmp(&b.pid),
        Field::Ppid => a.ppid.cmp(&b.ppid),
        Field::Pgid => a.pgid.cmp(&b.pgid),
        Field::Sid => a.sid.cmp(&b.sid),
        Field::Uid => a.uid.cmp(&b.uid),
        Field::Gid => a.gid.cmp(&b.gid),
        Field::Nice => a.nice.cmp(&b.nice),
        Field::Time => a.cpu_ns.cmp(&b.cpu_ns),
        // A later start means less time since.
        Field::Elapsed => b.start_ns.cmp(&a.start_ns),
        Field::Start => a.start_ns.cmp(&b.start_ns),
        Field::Cpu | Field::CpuWhole => a
            .lifetime_cpu(context.uptime_ns)
            .total_cmp(&b.lifetime_cpu(context.uptime_ns)),
        Field::Mem | Field::Rss => a.mem.cmp(&b.mem),
        Field::Threads => a.threads.cmp(&b.threads),
        Field::Core => a.cpu.cmp(&b.cpu),
        Field::User | Field::Group | Field::State | Field::Name => {
            context.cell(a, field).cmp(&context.cell(b, field))
        }
    }
}

/// Turn the BSD style of `ps aux` into the options this program knows. Only a
/// first argument made of these letters is read that way.
fn translate_bsd(args: &[String]) -> Vec<String> {
    let mut out = args.to_vec();
    let Some(first) = out.first() else {
        return out;
    };
    if first.is_empty() || !first.chars().all(|c| "auxfw".contains(c)) {
        return out;
    }
    let letters = out.remove(0);
    let mut front = Vec::new();
    if letters.contains('a') || letters.contains('x') {
        front.push("-e".to_string());
    }
    if letters.contains('u') {
        front.push("--user-format".to_string());
    }
    if letters.contains('f') {
        front.push("--forest".to_string());
    }
    front.extend(out);
    front
}

fn command() -> Command {
    Command::new("ps")
        .about("List processes. Without options, the processes of the current user.")
        .flag('e', "all", "Every process")
        .flag('A', "", "The same as -e")
        .flag('f', "full", "More columns")
        .flag(
            None,
            "user-format",
            "Columns with processor and memory use, as in 'ps aux'",
        )
        .option(
            'o',
            "format",
            "LIST",
            "Choose columns, for example pid,user,pcpu,comm",
        )
        .option('p', "pid", "LIST", "Only these process numbers")
        .option('u', "user", "LIST", "Only the processes of these users")
        .option(
            'C',
            "command-name",
            "LIST",
            "Only programs with these names",
        )
        .option(
            'k',
            "sort",
            "KEY",
            "Sort by a column, -KEY for largest first",
        )
        .flag('H', "forest", "Show children under their parents")
        .flag(None, "tree", "The same as --forest")
        .flag(None, "no-headers", "Leave out the heading line")
        .after_help(
            "Columns: pid ppid pgid sid uid user gid group ni stat comm time etime\n\
             pcpu c pmem rss nlwp psr stime. 'ps aux' is understood.",
        )
}

fn numbers(values: &[String]) -> impl Iterator<Item = &str> {
    values
        .iter()
        .flat_map(|v| v.split([',', ' ']))
        .filter(|s| !s.is_empty())
}

pub fn main(args: &[String]) -> i32 {
    let command = command();
    let matches = match common::parse(&command, &translate_bsd(args)) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let mut columns = Vec::new();
    for value in matches.values("format") {
        if let Err(message) = parse_format(value, &mut columns) {
            return common::usage("ps", message);
        }
    }
    if columns.is_empty() {
        columns = if matches.flag("full") {
            columns_of(&[
                ("user", "UID"),
                ("pid", "PID"),
                ("ppid", "PPID"),
                ("c", "C"),
                ("stime", "STIME"),
                ("time", "TIME"),
                ("comm", "CMD"),
            ])
        } else if matches.flag("user-format") {
            columns_of(&[
                ("user", "USER"),
                ("pid", "PID"),
                ("pcpu", "%CPU"),
                ("pmem", "%MEM"),
                ("rss", "RSS"),
                ("stat", "STAT"),
                ("stime", "START"),
                ("time", "TIME"),
                ("comm", "COMMAND"),
            ])
        } else {
            columns_of(&[("pid", "PID"), ("time", "TIME"), ("comm", "CMD")])
        };
    }

    let accounts = Accounts::load();
    let mut pids = Vec::new();
    for text in numbers(matches.values("pid")) {
        match text.parse::<i32>() {
            Ok(pid) if pid > 0 => pids.push(pid),
            _ => return common::usage("ps", "process numbers must be positive"),
        }
    }
    let mut users = Vec::new();
    for text in numbers(matches.values("user")) {
        match accounts.uid(text) {
            Some(uid) => users.push(uid),
            None => return common::fail("ps", text, "no such user"),
        }
    }
    let names: Vec<&str> = numbers(matches.values("command-name")).collect();

    let (info, mut procs) = match sys::info().and_then(|i| Ok((i, list()?))) {
        Ok(found) => found,
        Err(e) => return common::fail("ps", "cannot list processes", e),
    };
    let everything = matches.flag("all") || matches.flag("A");
    let filtered = !pids.is_empty() || !users.is_empty() || !names.is_empty();
    if filtered {
        // Each selection adds processes, as in other versions of ps.
        procs.retain(|p| {
            everything
                || pids.contains(&p.pid)
                || users.contains(&p.uid)
                || names.contains(&p.name.as_str())
        });
    } else if !everything {
        let uid = process::getuid();
        procs.retain(|p| p.uid == uid && !p.is_kernel());
    }

    let context = Context {
        accounts,
        zone: common::timezone(),
        uptime_ns: info.uptime_ns,
        mem_total: info.mem_total,
        now_ns: common::now_ns(),
    };
    if let Some(key) = matches.value("sort") {
        let (name, down) = match key.strip_prefix('-') {
            Some(name) => (name, true),
            None => (key.strip_prefix('+').unwrap_or(key), false),
        };
        let Some((field, ..)) = field(name) else {
            return common::usage("ps", format!("unknown column '{}'", common::sanitize(name)));
        };
        procs.sort_by(|a, b| {
            let order = compare(&context, field, a, b);
            if down { order.reverse() } else { order }
        });
    }

    let order: Vec<(usize, String)> = if matches.flag("forest") || matches.flag("tree") {
        tree(&procs)
    } else {
        (0..procs.len()).map(|i| (i, String::new())).collect()
    };
    let right: Vec<bool> = columns.iter().map(|c| c.right).collect();
    let mut table = Table::new(&right);
    let headers = !matches.flag("no-headers") && columns.iter().any(|c| !c.head.is_empty());
    if headers {
        table.row(columns.iter().map(|c| c.head.clone()));
    }
    for (i, branch) in &order {
        let p = &procs[*i];
        table.row(columns.iter().map(|c| {
            let cell = context.cell(p, c.field);
            if c.field == Field::Name {
                format!("{branch}{cell}")
            } else {
                cell
            }
        }));
    }
    let width = common::terminal_width();
    for line in table.lines() {
        match width {
            Some(w) if str_width(&line) > w => {
                println!("{}", fe_util::text::wrap::clip(&line, w));
            }
            _ => println!("{line}"),
        }
    }
    i32::from(procs.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(args: &[&str]) -> Vec<String> {
        args.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn bsd_letters_are_understood() {
        assert_eq!(translate_bsd(&owned(&["aux"])), ["-e", "--user-format"]);
        assert_eq!(translate_bsd(&owned(&["axf"])), ["-e", "--forest"]);
        assert_eq!(translate_bsd(&owned(&["-ef"])), ["-ef"]);
        assert_eq!(translate_bsd(&owned(&["-o", "pid"])), ["-o", "pid"]);
    }

    #[test]
    fn formats_name_columns_and_headings() {
        let mut out = Vec::new();
        parse_format("pid,user=WHO IS, this", &mut out).unwrap();
        let heads: Vec<&str> = out.iter().map(|c| c.head.as_str()).collect();
        assert_eq!(heads, ["PID", "WHO IS, this"]);
        out.clear();
        parse_format("pid=", &mut out).unwrap();
        assert_eq!(out[0].head, "");
        assert!(parse_format("pid,colour", &mut out).is_err());
    }

    #[test]
    fn every_column_name_resolves_to_itself() {
        for (names, want, ..) in FIELDS {
            for name in *names {
                assert_eq!(field(name).map(|f| f.0), Some(*want), "{name}");
            }
        }
    }
}
