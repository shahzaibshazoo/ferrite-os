//! System metrics, ring-buffer time series, process table sorting/tree, and `/proc` parsers.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::config::SortColumn;

/// Maximum number of samples kept in rolling history (180 samples = 3 minutes at 1 Hz).
pub const HISTORY_CAP: usize = 180;

/// Summary of one network interface.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetIfSummary {
    pub name: String,
    pub ip: String,
    pub link_mbps: u32,
    pub up: bool,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_errors: u64,
    pub tx_errors: u64,
}

/// Summary of one block device from `/proc/disks` or `/proc/diskstats`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiskSummary {
    pub name: String,
    pub reads: u64,
    pub read_bytes: u64,
    pub writes: u64,
    pub write_bytes: u64,
    pub busy_ms: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
}

/// One network socket / connection row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConnectionRow {
    pub proto: String,
    pub local: String,
    pub remote: String,
    pub state: String,
    pub pid: i32,
    pub program: String,
    pub listening: bool,
}

/// Raw snapshot of one OS process before delta CPU% computation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawProcess {
    pub pid: i32,
    pub ppid: i32,
    pub pgid: i32,
    pub sid: i32,
    pub uid: u32,
    pub gid: u32,
    pub user: String,
    pub name: String,
    pub state: String,
    pub threads: u32,
    pub nice: i32,
    pub cpu_ns: u64,
    pub start_ns: u64,
    pub mem_bytes: u64,
    pub cpu_core: u8,
}

/// Display-ready row in the Processes table.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcessRow {
    pub pid: i32,
    pub ppid: i32,
    pub pgid: i32,
    pub sid: i32,
    pub uid: u32,
    pub gid: u32,
    pub user: String,
    pub name: String,
    pub display_name: String,
    pub depth: usize,
    pub state: String,
    pub threads: u32,
    pub nice: i32,
    pub cpu_pct: f32,
    pub cpu_ns: u64,
    pub mem_bytes: u64,
    pub cpu_core: u8,
}

/// Complete system telemetry snapshot collected on a single tick.
#[derive(Clone, Debug, Default)]
pub struct RawSample {
    pub timestamp_ns: u64,
    pub uptime_secs: u64,
    pub hostname: String,
    pub kernel_release: String,
    pub is_emulator: bool,
    pub cpus: usize,
    pub cpu_hz: u64,
    pub cpu_busy_ns: Vec<u64>,
    pub cpu_idle_ns: Vec<u64>,
    pub load_avg: [f32; 3],
    pub mem_total: u64,
    pub mem_free: u64,
    pub mem_kernel: u64,
    pub temp_c: Option<f32>,
    pub throttled: u32,
    pub interrupts: u64,
    pub context_switches: u64,
    pub total_threads: u32,
    pub net_interfaces: Vec<NetIfSummary>,
    pub disks: Vec<DiskSummary>,
    pub processes: Vec<RawProcess>,
    pub connections: Vec<ConnectionRow>,
}

impl RawSample {
    pub fn mem_used(&self) -> u64 {
        self.mem_total.saturating_sub(self.mem_free)
    }

    pub fn mem_pct(&self) -> f32 {
        if self.mem_total == 0 {
            0.0
        } else {
            ((self.mem_used() as f64 / self.mem_total as f64) * 100.0).clamp(0.0, 100.0) as f32
        }
    }

    pub fn total_net_rx(&self) -> u64 {
        self.net_interfaces
            .iter()
            .filter(|i| i.name != "lo")
            .fold(0u64, |acc, i| acc.saturating_add(i.rx_bytes))
    }

    pub fn total_net_tx(&self) -> u64 {
        self.net_interfaces
            .iter()
            .filter(|i| i.name != "lo")
            .fold(0u64, |acc, i| acc.saturating_add(i.tx_bytes))
    }

    pub fn total_disk_read(&self) -> u64 {
        self.disks
            .iter()
            .fold(0u64, |acc, d| acc.saturating_add(d.read_bytes))
    }

    pub fn total_disk_write(&self) -> u64 {
        self.disks
            .iter()
            .fold(0u64, |acc, d| acc.saturating_add(d.write_bytes))
    }
}

/// Rolling time-series history for smooth charts and delta rates.
#[derive(Clone, Debug, Default)]
pub struct MonitorHistory {
    prev: Option<RawSample>,
    latest: Option<RawSample>,
    pub cpu_total: Vec<f32>,
    pub cpu_cores: Vec<Vec<f32>>,
    pub mem_pct: Vec<f32>,
    pub temp_c: Vec<f32>,
    pub net_rx_kbs: Vec<f32>,
    pub net_tx_kbs: Vec<f32>,
    pub disk_read_kbs: Vec<f32>,
    pub disk_write_kbs: Vec<f32>,
    pub proc_cpu_pct: BTreeMap<i32, f32>,
    pub sample_count: u64,
}

impl MonitorHistory {
    pub fn latest(&self) -> Option<&RawSample> {
        self.latest.as_ref()
    }

    pub fn push_sample(&mut self, sample: RawSample) {
        let cores = sample.cpus.max(1).min(sample.cpu_busy_ns.len().max(1));
        if self.cpu_cores.len() != cores {
            self.cpu_cores = vec![Vec::new(); cores];
        }

        let (total_cpu, core_pcts, net_rx, net_tx, disk_r, disk_w, proc_pcts) = if let Some(prev) =
            &self.latest
        {
            let dt_ns = sample
                .timestamp_ns
                .saturating_sub(prev.timestamp_ns)
                .max(1_000_000);
            let dt_s = (dt_ns as f64) / 1_000_000_000.0;

            let mut sum_busy = 0u64;
            let mut sum_total = 0u64;
            let mut per_core = Vec::with_capacity(cores);
            for c in 0..cores {
                let b1 = sample.cpu_busy_ns.get(c).copied().unwrap_or(0);
                let b0 = prev.cpu_busy_ns.get(c).copied().unwrap_or(0);
                let i1 = sample.cpu_idle_ns.get(c).copied().unwrap_or(0);
                let i0 = prev.cpu_idle_ns.get(c).copied().unwrap_or(0);
                let db = b1.saturating_sub(b0);
                let di = i1.saturating_sub(i0);
                let tot = db.saturating_add(di);
                sum_busy = sum_busy.saturating_add(db);
                sum_total = sum_total.saturating_add(tot);
                let pct = if tot == 0 {
                    0.0
                } else {
                    ((db as f64 / tot as f64) * 100.0).clamp(0.0, 100.0) as f32
                };
                per_core.push(pct);
            }
            let tot_pct = if sum_total == 0 {
                0.0
            } else {
                ((sum_busy as f64 / sum_total as f64) * 100.0).clamp(0.0, 100.0) as f32
            };

            let rx_kbs = (sample.total_net_rx().saturating_sub(prev.total_net_rx()) as f64
                / dt_s
                / 1024.0) as f32;
            let tx_kbs = (sample.total_net_tx().saturating_sub(prev.total_net_tx()) as f64
                / dt_s
                / 1024.0) as f32;
            let dr_kbs = (sample
                .total_disk_read()
                .saturating_sub(prev.total_disk_read()) as f64
                / dt_s
                / 1024.0) as f32;
            let dw_kbs = (sample
                .total_disk_write()
                .saturating_sub(prev.total_disk_write()) as f64
                / dt_s
                / 1024.0) as f32;

            // PID-reuse-safe per-process CPU %
            let prev_map: BTreeMap<i32, (u64, u64)> = prev
                .processes
                .iter()
                .map(|p| (p.pid, (p.start_ns, p.cpu_ns)))
                .collect();
            let mut pp = BTreeMap::new();
            let uptime_ns = sample.uptime_secs.saturating_mul(1_000_000_000);
            for p in &sample.processes {
                let pct = match prev_map.get(&p.pid) {
                    Some(&(st, cpu)) if st == p.start_ns => {
                        let dcpu = p.cpu_ns.saturating_sub(cpu);
                        ((dcpu as f64 / dt_ns as f64) * 100.0).clamp(0.0, (cores as f64) * 100.0)
                            as f32
                    }
                    _ => {
                        let age = uptime_ns.saturating_sub(p.start_ns).max(dt_ns);
                        ((p.cpu_ns as f64 / age as f64) * 100.0).clamp(0.0, (cores as f64) * 100.0)
                            as f32
                    }
                };
                pp.insert(p.pid, pct);
            }

            (tot_pct, per_core, rx_kbs, tx_kbs, dr_kbs, dw_kbs, pp)
        } else {
            // First sample: compute cumulative core percentages as baseline
            let mut sum_busy = 0u64;
            let mut sum_total = 0u64;
            let mut per_core = Vec::with_capacity(cores);
            for c in 0..cores {
                let b = sample.cpu_busy_ns.get(c).copied().unwrap_or(0);
                let i = sample.cpu_idle_ns.get(c).copied().unwrap_or(0);
                let tot = b.saturating_add(i);
                sum_busy = sum_busy.saturating_add(b);
                sum_total = sum_total.saturating_add(tot);
                let pct = if tot == 0 {
                    0.0
                } else {
                    ((b as f64 / tot as f64) * 100.0).clamp(0.0, 100.0) as f32
                };
                per_core.push(pct);
            }
            let tot_pct = if sum_total == 0 {
                0.0
            } else {
                ((sum_busy as f64 / sum_total as f64) * 100.0).clamp(0.0, 100.0) as f32
            };
            let mut pp = BTreeMap::new();
            let uptime_ns = sample.uptime_secs.saturating_mul(1_000_000_000).max(1);
            for p in &sample.processes {
                let age = uptime_ns.saturating_sub(p.start_ns).max(1_000_000_000);
                let pct = ((p.cpu_ns as f64 / age as f64) * 100.0)
                    .clamp(0.0, (cores as f64) * 100.0) as f32;
                pp.insert(p.pid, pct);
            }
            (tot_pct, per_core, 0.0, 0.0, 0.0, 0.0, pp)
        };

        push_capped(&mut self.cpu_total, total_cpu);
        for (c, val) in core_pcts.into_iter().enumerate() {
            if let Some(series) = self.cpu_cores.get_mut(c) {
                push_capped(series, val);
            }
        }
        push_capped(&mut self.mem_pct, sample.mem_pct());
        push_capped(&mut self.temp_c, sample.temp_c.unwrap_or(0.0));
        push_capped(&mut self.net_rx_kbs, net_rx.max(0.0));
        push_capped(&mut self.net_tx_kbs, net_tx.max(0.0));
        push_capped(&mut self.disk_read_kbs, disk_r.max(0.0));
        push_capped(&mut self.disk_write_kbs, disk_w.max(0.0));
        self.proc_cpu_pct = proc_pcts;

        self.prev = self.latest.take();
        self.latest = Some(sample);
        self.sample_count = self.sample_count.saturating_add(1);
    }

    pub fn last_cpu_total(&self) -> f32 {
        self.cpu_total.last().copied().unwrap_or(0.0)
    }

    pub fn last_cpu_core(&self, idx: usize) -> f32 {
        self.cpu_cores
            .get(idx)
            .and_then(|v| v.last().copied())
            .unwrap_or(0.0)
    }

    pub fn last_net_rx(&self) -> f32 {
        self.net_rx_kbs.last().copied().unwrap_or(0.0)
    }

    pub fn last_net_tx(&self) -> f32 {
        self.net_tx_kbs.last().copied().unwrap_or(0.0)
    }

    pub fn last_disk_read(&self) -> f32 {
        self.disk_read_kbs.last().copied().unwrap_or(0.0)
    }

    pub fn last_disk_write(&self) -> f32 {
        self.disk_write_kbs.last().copied().unwrap_or(0.0)
    }
}

fn push_capped(vec: &mut Vec<f32>, val: f32) {
    if vec.len() >= HISTORY_CAP {
        let excess = vec.len() + 1 - HISTORY_CAP;
        vec.drain(0..excess);
    }
    vec.push(if val.is_finite() { val } else { 0.0 });
}

/// Applies a gentle 3-point weighted moving average (`0.25, 0.5, 0.25`) for smooth charts
/// while keeping the endpoints anchored at actual observed values.
pub fn smooth_series(raw: &[f32]) -> Vec<f32> {
    if raw.len() < 3 {
        return raw.to_vec();
    }
    let mut out = Vec::with_capacity(raw.len());
    out.push(raw[0]);
    for i in 1..raw.len() - 1 {
        out.push(0.25 * raw[i - 1] + 0.5 * raw[i] + 0.25 * raw[i + 1]);
    }
    out.push(raw[raw.len() - 1]);
    out
}

/// Builds sorted, filtered, flat or tree-indented process rows.
pub fn build_process_rows(
    procs: &[RawProcess],
    cpu_map: &BTreeMap<i32, f32>,
    sort_col: SortColumn,
    sort_desc: bool,
    search: &str,
    tree_view: bool,
) -> Vec<ProcessRow> {
    let q = search.trim().to_ascii_lowercase();
    let mut base: Vec<ProcessRow> = procs
        .iter()
        .map(|p| ProcessRow {
            pid: p.pid,
            ppid: p.ppid,
            pgid: p.pgid,
            sid: p.sid,
            uid: p.uid,
            gid: p.gid,
            user: p.user.clone(),
            name: p.name.clone(),
            display_name: p.name.clone(),
            depth: 0,
            state: p.state.clone(),
            threads: p.threads,
            nice: p.nice,
            cpu_pct: cpu_map.get(&p.pid).copied().unwrap_or(0.0),
            cpu_ns: p.cpu_ns,
            mem_bytes: p.mem_bytes,
            cpu_core: p.cpu_core,
        })
        .collect();

    let matches_query = |r: &ProcessRow| -> bool {
        if q.is_empty() {
            return true;
        }
        r.name.to_ascii_lowercase().contains(&q)
            || r.user.to_ascii_lowercase().contains(&q)
            || format!("{}", r.pid).contains(&q)
    };

    if !tree_view {
        base.retain(matches_query);
        sort_rows(&mut base, sort_col, sort_desc);
        return base;
    }

    // Tree view: group by ppid, sort siblings by active column, and emit DFS with connectors
    let mut by_pid: BTreeMap<i32, ProcessRow> = BTreeMap::new();
    for r in base {
        by_pid.insert(r.pid, r);
    }

    let mut children: BTreeMap<i32, Vec<i32>> = BTreeMap::new();
    let mut roots: Vec<i32> = Vec::new();
    for (&pid, row) in &by_pid {
        if row.ppid != pid && by_pid.contains_key(&row.ppid) {
            children.entry(row.ppid).or_default().push(pid);
        } else {
            roots.push(pid);
        }
    }

    let cmp_pids = |a: &i32, b: &i32| -> core::cmp::Ordering {
        let ra = &by_pid[a];
        let rb = &by_pid[b];
        compare_rows(ra, rb, sort_col, sort_desc)
    };
    roots.sort_by(cmp_pids);
    for list in children.values_mut() {
        list.sort_by(cmp_pids);
    }

    let mut ordered = Vec::with_capacity(by_pid.len());
    let mut visited = BTreeSet::new();

    #[allow(clippy::too_many_arguments)]
    fn visit(
        pid: i32,
        depth: usize,
        prefix: &str,
        is_last: bool,
        by_pid: &BTreeMap<i32, ProcessRow>,
        children: &BTreeMap<i32, Vec<i32>>,
        visited: &mut BTreeSet<i32>,
        out: &mut Vec<ProcessRow>,
    ) {
        if !visited.insert(pid) {
            return;
        }
        let Some(mut row) = by_pid.get(&pid).cloned() else {
            return;
        };
        row.depth = depth;
        if depth > 0 {
            let branch = if is_last { "\\- " } else { "|- " };
            row.display_name = format!("{prefix}{branch}{}", row.name);
        }
        out.push(row);
        if let Some(kids) = children.get(&pid) {
            let next_prefix = if depth == 0 {
                String::new()
            } else if is_last {
                format!("{prefix}   ")
            } else {
                format!("{prefix}|  ")
            };
            let len = kids.len();
            for (idx, &kid) in kids.iter().enumerate() {
                visit(
                    kid,
                    depth + 1,
                    &next_prefix,
                    idx + 1 == len,
                    by_pid,
                    children,
                    visited,
                    out,
                );
            }
        }
    }

    let rlen = roots.len();
    for (idx, root_pid) in roots.into_iter().enumerate() {
        visit(
            root_pid,
            0,
            "",
            idx + 1 == rlen,
            &by_pid,
            &children,
            &mut visited,
            &mut ordered,
        );
    }

    if !q.is_empty() {
        // Keep matching rows and strip orphaned branch prefixes whose parent was filtered out.
        let mut kept_pids = BTreeSet::new();
        ordered.retain(|row| {
            let keep = matches_query(row);
            if keep {
                kept_pids.insert(row.pid);
            }
            keep
        });
        for row in &mut ordered {
            if row.depth > 0 && !kept_pids.contains(&row.ppid) {
                row.depth = 0;
                row.display_name = row.name.clone();
            }
        }
    }
    ordered
}

fn compare_rows(
    a: &ProcessRow,
    b: &ProcessRow,
    col: SortColumn,
    desc: bool,
) -> core::cmp::Ordering {
    let ord = match col {
        SortColumn::Name => a
            .name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase()),
        SortColumn::User => a
            .user
            .to_ascii_lowercase()
            .cmp(&b.user.to_ascii_lowercase()),
        SortColumn::Cpu => a
            .cpu_pct
            .partial_cmp(&b.cpu_pct)
            .unwrap_or(core::cmp::Ordering::Equal),
        SortColumn::Memory => a.mem_bytes.cmp(&b.mem_bytes),
        SortColumn::Threads => a.threads.cmp(&b.threads),
        SortColumn::Time => a.cpu_ns.cmp(&b.cpu_ns),
    };
    let ord = if desc { ord.reverse() } else { ord };
    ord.then_with(|| a.pid.cmp(&b.pid))
}

fn sort_rows(rows: &mut [ProcessRow], col: SortColumn, desc: bool) {
    rows.sort_by(|a, b| compare_rows(a, b, col, desc));
}

/// Parses Ferrite OS `/proc/disks` table text into `DiskSummary` rows.
/// Expected columns: `disk reads read_kB writes written_kB flushes busy_ms hits misses cached_kB dirty_kB`.
pub fn parse_ferrite_proc_disks(text: &str) -> Vec<DiskSummary> {
    let mut out = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 9 || parts[0] == "disk" {
            continue;
        }
        let Ok(reads) = parts[1].parse::<u64>() else {
            continue;
        };
        let read_kb = parts[2].parse::<u64>().unwrap_or(0);
        let writes = parts[3].parse::<u64>().unwrap_or(0);
        let write_kb = parts[4].parse::<u64>().unwrap_or(0);
        let busy_ms = parts[6].parse::<u64>().unwrap_or(0);
        let hits = parts[7].parse::<u64>().unwrap_or(0);
        let misses = parts[8].parse::<u64>().unwrap_or(0);
        out.push(DiskSummary {
            name: parts[0].to_string(),
            reads,
            read_bytes: read_kb.saturating_mul(1024),
            writes,
            write_bytes: write_kb.saturating_mul(1024),
            busy_ms,
            cache_hits: hits,
            cache_misses: misses,
        });
    }
    out
}

fn is_linux_partition_name(name: &str) -> bool {
    if (name.starts_with("nvme") || name.starts_with("mmcblk"))
        && let Some((_, tail)) = name.rsplit_once('p')
        && !tail.is_empty()
        && tail.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    for prefix in ["sd", "vd", "hd", "xvd"] {
        if let Some(rest) = name.strip_prefix(prefix) {
            let digits_start = rest.bytes().position(|b| b.is_ascii_digit());
            if let Some(idx) = digits_start
                && idx > 0
                && rest[idx..].bytes().all(|b| b.is_ascii_digit())
            {
                return true;
            }
        }
    }
    false
}

/// Parses Linux `/proc/diskstats` as a host fallback when `/proc/disks` is absent.
pub fn parse_linux_diskstats(text: &str) -> Vec<DiskSummary> {
    let mut out = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 13 {
            continue;
        }
        let name = parts[2];
        // Skip loop, ram, and standard partition entries (e.g. sda1, nvme0n1p1, mmcblk0p1)
        if name.starts_with("loop") || name.starts_with("ram") || is_linux_partition_name(name) {
            continue;
        }
        let Ok(reads) = parts[3].parse::<u64>() else {
            continue;
        };
        let sectors_read = parts[5].parse::<u64>().unwrap_or(0);
        let writes = parts[7].parse::<u64>().unwrap_or(0);
        let sectors_written = parts[9].parse::<u64>().unwrap_or(0);
        let busy_ms = parts[12].parse::<u64>().unwrap_or(0);
        if reads == 0 && writes == 0 {
            continue;
        }
        out.push(DiskSummary {
            name: name.to_string(),
            reads,
            read_bytes: sectors_read.saturating_mul(512),
            writes,
            write_bytes: sectors_written.saturating_mul(512),
            busy_ms,
            cache_hits: 0,
            cache_misses: 0,
        });
    }
    out
}

/// Parses `/etc/passwd` lines (`name:x:uid:gid:...`) into a UID -> username table.
pub fn parse_passwd_users(text: &str) -> BTreeMap<u32, String> {
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let mut cols = t.split(':');
        let Some(name) = cols.next() else { continue };
        let _pw = cols.next();
        let Some(uid_s) = cols.next() else { continue };
        if let Ok(uid) = uid_s.parse::<u32>() {
            map.insert(uid, name.to_string());
        }
    }
    map
}

/// Formats a byte count into a readable binary unit (`512 B`, `4.2 KiB`, `128.5 MiB`, `2.14 GiB`).
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Formats a throughput rate given in KB/s into `B/s`, `KB/s`, or `MB/s`.
pub fn format_rate_kbs(kbs: f32) -> String {
    if !kbs.is_finite() || kbs <= 0.0 {
        return String::from("0 KB/s");
    }
    if kbs >= 1024.0 {
        format!("{:.2} MB/s", kbs / 1024.0)
    } else if kbs >= 10.0 {
        format!("{:.0} KB/s", kbs)
    } else {
        format!("{:.1} KB/s", kbs)
    }
}

/// Formats total uptime in seconds as `Xd HH:MM:SS` or `HH:MM:SS`.
pub fn format_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let hours = rem / 3600;
    let mins = (rem % 3600) / 60;
    let s = rem % 60;
    if days > 0 {
        format!("{days}d {hours:02}:{mins:02}:{s:02}")
    } else {
        format!("{hours:02}:{mins:02}:{s:02}")
    }
}

/// Formats process CPU time in nanoseconds as `MM:SS.t` or `H:MM:SS`.
pub fn format_cpu_time(ns: u64) -> String {
    let tenths = (ns / 100_000_000) % 10;
    let total_secs = ns / 1_000_000_000;
    let secs = total_secs % 60;
    let total_mins = total_secs / 60;
    let mins = total_mins % 60;
    let hours = total_mins / 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}.{tenths}")
    }
}
