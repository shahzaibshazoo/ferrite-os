//! Processes: listing, signalling and priorities.

pub mod nice;
pub mod ps;
pub mod signals;
pub mod top;

use fe_ulib::prelude::*;
use fe_ulib::sys::{self, ProcInfo, ProcState};
use fe_ulib::{abi, process};

use crate::common::sanitize;

/// One process as the commands see it.
#[derive(Clone, Debug, Default)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    pub pgid: i32,
    pub sid: i32,
    pub uid: u32,
    pub gid: u32,
    pub threads: u32,
    pub nice: i32,
    pub cpu_ns: u64,
    pub start_ns: u64,
    pub mem: u64,
    pub state: ProcState,
    pub cpu: u8,
    /// Program name, safe to print.
    pub name: String,
}

impl From<&ProcInfo> for Proc {
    fn from(p: &ProcInfo) -> Proc {
        Proc {
            pid: p.pid,
            ppid: p.ppid,
            pgid: p.pgid,
            sid: p.sid,
            uid: p.uid,
            gid: p.gid,
            threads: p.threads,
            nice: p.nice,
            cpu_ns: p.cpu_time_ns,
            start_ns: p.start_ns,
            mem: p.mem_bytes,
            state: p.state,
            cpu: p.cpu,
            name: sanitize(abi::sys::text(&p.name)),
        }
    }
}

impl Proc {
    /// Kernel threads have names in brackets.
    pub fn is_kernel(&self) -> bool {
        self.ppid == 0 && self.name.starts_with('[')
    }

    /// The share of one processor used since the process started, in percent.
    pub fn lifetime_cpu(&self, uptime_ns: u64) -> f32 {
        percent(self.cpu_ns, uptime_ns.saturating_sub(self.start_ns))
    }
}

/// `part` of `whole` in percent, 0 when there is no whole.
pub fn percent(part: u64, whole: u64) -> f32 {
    if whole == 0 {
        0.0
    } else {
        (part as f64 * 100.0 / whole as f64) as f32
    }
}

/// Every process, sorted by number.
pub fn list() -> fe_ulib::Result<Vec<Proc>> {
    let mut all: Vec<Proc> = sys::processes()?.iter().map(Proc::from).collect();
    all.sort_by_key(|p| p.pid);
    Ok(all)
}

/// The number of this process.
pub fn own_pid() -> i32 {
    i32::try_from(process::id()).unwrap_or(0)
}

/// The state as `ps` shows it.
pub fn state_letter(state: ProcState) -> char {
    match state {
        ProcState::Sleeping => 'S',
        ProcState::Running | ProcState::Ready => 'R',
        ProcState::Stopped => 'T',
        ProcState::Zombie => 'Z',
    }
}

/// Processor time as `HH:MM:SS`, with days in front when needed.
pub fn cpu_time(ns: u64) -> String {
    let secs = ns / 1_000_000_000;
    let (days, h, m, s) = (
        secs / 86_400,
        secs / 3600 % 24,
        secs / 60 % 60,
        secs % 60,
    );
    if days > 0 {
        format!("{days}-{h:02}:{m:02}:{s:02}")
    } else {
        format!("{h:02}:{m:02}:{s:02}")
    }
}

/// The processes arranged under their parents: the index of each in `procs` and
/// the lines to draw in front of its name. Children keep the order of `procs`.
/// Every process appears exactly once, also when the parent numbers form a loop.
pub fn tree(procs: &[Proc]) -> Vec<(usize, String)> {
    use fe_ulib::collections::{BTreeMap, BTreeSet};
    let present: BTreeSet<i32> = procs.iter().map(|p| p.pid).collect();
    let mut children: BTreeMap<i32, Vec<usize>> = BTreeMap::new();
    let mut roots = Vec::new();
    for (i, p) in procs.iter().enumerate() {
        if p.ppid != p.pid && present.contains(&p.ppid) {
            children.entry(p.ppid).or_default().push(i);
        } else {
            roots.push(i);
        }
    }
    let mut out = Vec::with_capacity(procs.len());
    let mut done = vec![false; procs.len()];
    // An explicit stack: a long chain of processes must not overflow ours.
    // Each entry: index, text before the branch, whether it is the last child,
    // whether it is a root.
    let mut stack: Vec<(usize, String, bool, bool)> = Vec::new();
    let walk = |start: usize,
                stack: &mut Vec<(usize, String, bool, bool)>,
                done: &mut Vec<bool>,
                out: &mut Vec<(usize, String)>| {
        stack.push((start, String::new(), true, true));
        while let Some((i, indent, last, root)) = stack.pop() {
            if core::mem::replace(&mut done[i], true) {
                continue;
            }
            let (branch, below) = if root {
                (String::new(), String::new())
            } else {
                let branch = if last { "`- " } else { "|- " };
                let below = if last { "   " } else { "|  " };
                (format!("{indent}{branch}"), format!("{indent}{below}"))
            };
            out.push((i, branch));
            if let Some(kids) = children.get(&procs[i].pid) {
                for (n, &kid) in kids.iter().enumerate().rev() {
                    // Very deep trees stop indenting.
                    let indent = if below.len() > 60 {
                        indent.clone()
                    } else {
                        below.clone()
                    };
                    stack.push((kid, indent, n + 1 == kids.len(), false));
                }
            }
        }
    };
    for root in roots {
        walk(root, &mut stack, &mut done, &mut out);
    }
    for i in 0..procs.len() {
        if !done[i] {
            walk(i, &mut stack, &mut done, &mut out);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: i32, ppid: i32) -> Proc {
        Proc {
            pid,
            ppid,
            name: format!("p{pid}"),
            ..Proc::default()
        }
    }

    #[test]
    fn trees_show_parents_above_children() {
        let procs = [p(1, 0), p(2, 1), p(3, 1), p(4, 2), p(9, 77)];
        let shape: Vec<(i32, String)> = tree(&procs)
            .into_iter()
            .map(|(i, s)| (procs[i].pid, s))
            .collect();
        let want = [(1, ""), (2, "|- "), (4, "|  `- "), (3, "`- "), (9, "")];
        assert_eq!(shape, want.map(|(a, b)| (a, b.to_string())));
    }

    #[test]
    fn loops_of_parents_do_not_lose_or_repeat_anyone() {
        let procs = [p(5, 6), p(6, 5), p(7, 7)];
        let mut seen: Vec<usize> = tree(&procs).into_iter().map(|(i, _)| i).collect();
        seen.sort_unstable();
        assert_eq!(seen, [0, 1, 2]);
    }

    #[test]
    fn times_and_shares() {
        assert_eq!(cpu_time(3_723_000_000_000), "01:02:03");
        assert_eq!(cpu_time(90_061_000_000_000), "1-01:01:01");
        assert_eq!(percent(1, 0), 0.0);
        assert_eq!(percent(1, 4), 25.0);
    }

    #[test]
    fn this_process_is_listed() {
        let all = list().unwrap();
        assert!(all.iter().any(|p| p.pid == own_pid()));
        assert!(all.windows(2).all(|w| w[0].pid < w[1].pid));
    }
}
