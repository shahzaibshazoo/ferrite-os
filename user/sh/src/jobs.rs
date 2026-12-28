//! Job table, process groups, and terminal foreground management.

use alloc::collections::{BTreeMap, VecDeque};
use fe_ulib::prelude::*;
use fe_ulib::process::{self, ExitStatus, WNOHANG, WUNTRACED};
use fe_ulib::signal::{self, SIGCONT, SIGINT, SIGQUIT, SIGTSTP, SIGTTIN, SIGTTOU};
use fe_ulib::{Errno, term};

use crate::os;
use crate::shell::{Exec, Opt, Shell};

/// Lifecycle state of a tracked job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    /// At least one process in the job is still running.
    Running,
    /// The job was stopped by the given signal number.
    Stopped(i32),
    /// All processes in the job finished with the given exit status.
    Done(i32),
}

/// One background or stopped pipeline managed by the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// 1-based job identifier shown in `[id]`.
    pub id: usize,
    /// Process group identifier of the job.
    pub pgid: i32,
    /// Process identifiers of all stages in the pipeline.
    pub pids: Vec<i32>,
    /// Source command text for status messages.
    pub command: String,
    /// Current state of the job.
    pub state: JobState,
    /// True once the user has been notified of a state change.
    pub notified: bool,
}

/// Maximum number of unowned reaped PID exit statuses retained in memory.
const MAX_ORPHAN_PID_STATUSES: usize = 256;

/// Table of active background and stopped jobs.
#[derive(Debug, Default)]
pub struct Jobs {
    jobs: Vec<Job>,
    current: Option<usize>,
    previous: Option<usize>,
    /// Recorded final statuses for exited pipeline processes, keyed by pid.
    pid_statuses: BTreeMap<i32, i32>,
    /// Insertion order of keys in `pid_statuses` for bounded stale-entry pruning.
    pid_status_order: VecDeque<i32>,
}

impl Jobs {
    /// True if there are no tracked jobs.
    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    /// All tracked jobs in table order.
    pub fn list(&self) -> &[Job] {
        &self.jobs
    }

    /// True if any job is currently stopped.
    pub fn has_stopped(&self) -> bool {
        self.jobs
            .iter()
            .any(|job| matches!(job.state, JobState::Stopped(_)))
    }

    /// The current job (`%+` / `%%`), if any.
    pub fn current(&self) -> Option<usize> {
        self.current
    }

    /// The previous job (`%-`), if any.
    pub fn previous(&self) -> Option<usize> {
        self.previous
    }

    /// Allocate the lowest unused 1-based job id and insert a new job.
    pub(crate) fn add(
        &mut self,
        pgid: i32,
        pids: Vec<i32>,
        command: String,
        state: JobState,
    ) -> usize {
        for &pid in &pids {
            self.evict_pid_status(pid);
        }
        let mut id = 1usize;
        while self.jobs.iter().any(|j| j.id == id) {
            id += 1;
        }
        self.jobs.push(Job {
            id,
            pgid,
            pids,
            command,
            state,
            notified: false,
        });
        self.jobs.sort_by_key(|j| j.id);
        self.mark_current(id);
        id
    }

    /// Look up a job by its 1-based id.
    pub(crate) fn get(&self, id: usize) -> Option<&Job> {
        self.jobs.iter().find(|j| j.id == id)
    }

    /// Look up a mutable job by its 1-based id.
    pub(crate) fn get_mut(&mut self, id: usize) -> Option<&mut Job> {
        self.jobs.iter_mut().find(|j| j.id == id)
    }

    /// Find the job id that owns `pid`.
    pub(crate) fn find_by_pid(&self, pid: i32) -> Option<usize> {
        self.jobs
            .iter()
            .find(|j| j.pids.contains(&pid))
            .map(|j| j.id)
    }

    /// Recorded final exit code of a reaped process, if known.
    pub(crate) fn recorded_pid_status(&self, pid: i32) -> Option<i32> {
        self.pid_statuses.get(&pid).copied()
    }

    /// Record a known exit code for a pid (used when saving a stopped pipeline
    /// that already had some stages exit).
    pub(crate) fn record_pid_status(&mut self, pid: i32, code: i32) {
        if self.pid_statuses.insert(pid, code).is_some()
            && let Some(pos) = self.pid_status_order.iter().position(|&p| p == pid)
        {
            self.pid_status_order.remove(pos);
        }
        self.pid_status_order.push_back(pid);
        self.prune_stale_pid_statuses();
    }

    /// Evict any recorded exit status for `pid`.
    pub(crate) fn evict_pid_status(&mut self, pid: i32) {
        if self.pid_statuses.remove(&pid).is_some()
            && let Some(pos) = self.pid_status_order.iter().position(|&p| p == pid)
        {
            self.pid_status_order.remove(pos);
        }
    }

    /// Bound unowned reaped PID statuses while keeping all statuses belonging
    /// to active jobs in the job table.
    fn prune_stale_pid_statuses(&mut self) {
        let mut orphan_count = self
            .pid_statuses
            .keys()
            .filter(|&&pid| self.find_by_pid(pid).is_none())
            .count();
        if orphan_count <= MAX_ORPHAN_PID_STATUSES {
            return;
        }
        let mut idx = 0;
        while orphan_count > MAX_ORPHAN_PID_STATUSES && idx < self.pid_status_order.len() {
            let pid = self.pid_status_order[idx];
            if self.find_by_pid(pid).is_none() {
                self.pid_status_order.remove(idx);
                if self.pid_statuses.remove(&pid).is_some() {
                    orphan_count -= 1;
                }
            } else {
                idx += 1;
            }
        }
    }

    /// Promote `id` to current (`%+`), shifting the prior current to previous (`%-`).
    pub(crate) fn mark_current(&mut self, id: usize) {
        if self.current != Some(id) {
            self.previous = self.current;
            self.current = Some(id);
        }
    }

    /// Remove a job from the table and refresh `current`/`previous`.
    pub(crate) fn remove(&mut self, id: usize) -> Option<Job> {
        let idx = self.jobs.iter().position(|j| j.id == id)?;
        let job = self.jobs.remove(idx);
        for &pid in &job.pids {
            self.evict_pid_status(pid);
        }
        if self.current == Some(id) {
            self.current = self.previous.filter(|&p| self.get(p).is_some());
            self.previous = None;
        } else if self.previous == Some(id) {
            self.previous = None;
        }
        self.refresh_current_previous();
        Some(job)
    }

    fn refresh_current_previous(&mut self) {
        if self.current.is_some_and(|id| self.get(id).is_none()) {
            self.current = None;
        }
        if self.previous.is_some_and(|id| self.get(id).is_none()) || self.previous == self.current {
            self.previous = None;
        }
        if self.current.is_none() {
            self.current = self
                .jobs
                .iter()
                .rev()
                .find(|j| matches!(j.state, JobState::Stopped(_)))
                .or_else(|| self.jobs.last())
                .map(|j| j.id);
        }
        if self.previous.is_none() {
            let cur = self.current;
            self.previous = self
                .jobs
                .iter()
                .rev()
                .find(|j| Some(j.id) != cur && matches!(j.state, JobState::Stopped(_)))
                .or_else(|| self.jobs.iter().rev().find(|j| Some(j.id) != cur))
                .map(|j| j.id);
        }
    }

    /// Record a `waitpid` status for `pid` and update its owning job.
    /// Returns the job id if the job's state changed.
    pub(crate) fn update_pid(&mut self, pid: i32, status: ExitStatus) -> Option<usize> {
        let code = status.shell_code();
        if status.stopped_signal().is_none() && !status.continued() {
            self.record_pid_status(pid, code);
        }
        let job_id = self.find_by_pid(pid)?;
        let old_state = self.get(job_id)?.state;
        let new_state = if let Some(sig) = status.stopped_signal() {
            JobState::Stopped(sig)
        } else if status.continued() {
            JobState::Running
        } else {
            let job = self.get(job_id)?;
            let all_done = job.pids.iter().all(|p| self.pid_statuses.contains_key(p));
            if all_done {
                let last_code = job
                    .pids
                    .last()
                    .and_then(|p| self.pid_statuses.get(p).copied())
                    .unwrap_or(code);
                JobState::Done(last_code)
            } else {
                old_state
            }
        };
        if let Some(job) = self.get_mut(job_id) {
            job.state = new_state;
            if new_state != old_state {
                job.notified = false;
            }
        }
        if matches!(new_state, JobState::Stopped(_)) {
            self.mark_current(job_id);
        }
        (new_state != old_state).then_some(job_id)
    }

    /// Resolve a job specification such as `%1`, `%+`, `%-`, `%prefix`, or
    /// `%?substr` to its 1-based job id.
    pub fn resolve(&self, spec: &str) -> Result<usize, String> {
        if spec.is_empty() || spec == "%" || spec == "%%" || spec == "%+" {
            return self.current.ok_or_else(|| "no current job".into());
        }
        if spec == "%-" {
            return self.previous.ok_or_else(|| "no previous job".into());
        }
        let body = spec.strip_prefix('%').unwrap_or(spec);
        if !body.is_empty() && body.bytes().all(|b| b.is_ascii_digit()) {
            let id: usize = body.parse().map_err(|_| format!("{spec}: no such job"))?;
            return self
                .get(id)
                .map(|j| j.id)
                .ok_or_else(|| format!("{spec}: no such job"));
        }
        if let Some(substr) = spec.strip_prefix("%?") {
            let matches: Vec<usize> = self
                .jobs
                .iter()
                .filter(|j| j.command.contains(substr))
                .map(|j| j.id)
                .collect();
            return match matches.as_slice() {
                [id] => Ok(*id),
                [] => Err(format!("{spec}: no such job")),
                _ => Err(format!("{spec}: ambiguous job spec")),
            };
        }
        if let Some(prefix) = spec.strip_prefix('%') {
            let matches: Vec<usize> = self
                .jobs
                .iter()
                .filter(|j| j.command.starts_with(prefix))
                .map(|j| j.id)
                .collect();
            return match matches.as_slice() {
                [id] => Ok(*id),
                [] => Err(format!("{spec}: no such job")),
                _ => Err(format!("{spec}: ambiguous job spec")),
            };
        }
        Err(format!("{spec}: no such job"))
    }

    /// Poll child processes without blocking and return jobs that changed
    /// state.
    pub fn reap(&mut self) -> Result<Vec<Job>, String> {
        let mut changed_ids = Vec::new();
        loop {
            match process::wait_any(WNOHANG | WUNTRACED) {
                Ok(Some((pid, status))) => {
                    if let Some(id) = self.update_pid(pid as i32, status)
                        && !changed_ids.contains(&id)
                    {
                        changed_ids.push(id);
                    }
                }
                Ok(None) | Err(Errno::ECHILD) => break,
                Err(Errno::EINTR) => continue,
                Err(e) => return Err(format!("waitpid: {e}")),
            }
        }
        let mut out = Vec::new();
        for id in changed_ids {
            if let Some(job) = self.get(id) {
                out.push(job.clone());
            }
        }
        Ok(out)
    }

    fn marker(&self, id: usize) -> char {
        if self.current == Some(id) {
            '+'
        } else if self.previous == Some(id) {
            '-'
        } else {
            ' '
        }
    }

    fn format_job(&self, job: &Job) -> String {
        let marker = self.marker(job.id);
        let state = match job.state {
            JobState::Running => "Running".into(),
            JobState::Stopped(sig) => {
                let name = crate::trap::Traps::signal_name(sig).unwrap_or("STOP");
                format!("Stopped({name})")
            }
            JobState::Done(0) => "Done".into(),
            JobState::Done(code) => format!("Done({code})"),
        };
        format!("[{}]{}  {:<20} {}", job.id, marker, state, job.command)
    }
}

impl Shell {
    /// Configure process group and controlling terminal ownership for
    /// interactive job control.
    pub fn init_job_control(&mut self) -> Result<(), String> {
        let tty_fd = if term::is_terminal(&2) {
            Some(2)
        } else if term::is_terminal(&0) {
            Some(0)
        } else {
            None
        };
        let Some(tty_fd) = tty_fd else {
            self.terminal = None;
            return Ok(());
        };
        for sig in [SIGTSTP, SIGTTIN, SIGTTOU, SIGQUIT] {
            let _ = signal::ignore(sig);
        }
        let _ = signal::notify(SIGINT);

        let pid = self.pid;
        let _ = process::setpgid(pid, pid);
        let pgid = process::getpgid(0).unwrap_or(pid);
        let _ = term::set_foreground(&tty_fd, pgid);
        self.terminal = Some((tty_fd, pgid));
        self.opts.set(Opt::Monitor, true);
        Ok(())
    }

    /// Hand controlling terminal foreground ownership to `pgid`.
    pub(crate) fn give_terminal_to(&self, pgid: i32) {
        if let Some((tty_fd, _)) = self.terminal
            && pgid > 0
        {
            let _ = term::set_foreground(&tty_fd, pgid);
        }
    }

    /// Return controlling terminal foreground ownership to this shell.
    pub(crate) fn reclaim_terminal(&self) {
        if let Some((tty_fd, shell_pgid)) = self.terminal {
            let _ = term::set_foreground(&tty_fd, shell_pgid);
        }
    }

    /// Wait for a foreground pipeline until every stage exits or the job is
    /// stopped. Restores terminal foreground ownership on every exit path.
    pub(crate) fn wait_foreground_pipeline(
        &mut self,
        pgid: i32,
        pids: &[i32],
        command_text: &str,
    ) -> Exec<Vec<i32>> {
        if pids.is_empty() {
            return Ok(Vec::new());
        }
        let use_tty = self.terminal.is_some() && self.option(Opt::Monitor) && pgid > 0;
        if use_tty {
            self.give_terminal_to(pgid);
        }

        let mut codes: Vec<Option<i32>> = vec![None; pids.len()];
        let mut remaining = pids.len();
        let wait_opts = if self.option(Opt::Monitor) {
            WUNTRACED
        } else {
            0
        };

        while remaining > 0 {
            let target = if pgid > 0 && pids.len() > 1 {
                -pgid
            } else if pids.len() == 1 {
                pids[0]
            } else {
                -1
            };
            match process::waitpid(target, wait_opts) {
                Ok(Some((pid, status))) => {
                    let pid_i32 = pid as i32;
                    if let Some(pos) = pids.iter().position(|&p| p == pid_i32) {
                        if let Some(sig) = status.stopped_signal() {
                            if use_tty {
                                self.reclaim_terminal();
                            }
                            let job_id = self.jobs.add(
                                if pgid > 0 { pgid } else { pids[0] },
                                pids.to_vec(),
                                command_text.into(),
                                JobState::Stopped(sig),
                            );
                            for (i, &p) in pids.iter().enumerate() {
                                if let Some(c) = codes[i] {
                                    self.jobs.record_pid_status(p, c);
                                }
                            }
                            if self.interactive()
                                && let Some(job) = self.jobs.get(job_id)
                            {
                                os::warn(&self.jobs.format_job(job));
                            }
                            return Ok(vec![128 + sig]);
                        }
                        if status.continued() {
                            continue;
                        }
                        if codes[pos].is_none() {
                            codes[pos] = Some(status.shell_code());
                            remaining -= 1;
                        }
                    } else {
                        // A background child finished while we waited.
                        let _ = self.jobs.update_pid(pid_i32, status);
                    }
                }
                Ok(None) => continue,
                Err(Errno::EINTR) => {
                    if let Err(flow) = self.run_pending_traps() {
                        if use_tty {
                            self.reclaim_terminal();
                        }
                        return Err(flow);
                    }
                }
                Err(Errno::ECHILD) => break,
                Err(e) => {
                    if use_tty {
                        self.reclaim_terminal();
                    }
                    return Err(self.fatal(&format!("waitpid: {e}"), 1));
                }
            }
        }

        if use_tty {
            self.reclaim_terminal();
        }
        self.run_pending_traps()?;
        Ok(codes.into_iter().map(|c| c.unwrap_or(0)).collect())
    }

    /// Resume a job in the foreground (`fg`).
    pub fn foreground_job(&mut self, spec: Option<&str>) -> Exec<i32> {
        let query = spec.unwrap_or("%+");
        let id = match self.jobs.resolve(query) {
            Ok(id) => id,
            Err(msg) => {
                self.error(&format!("fg: {msg}"));
                return Ok(1);
            }
        };
        let Some(job) = self.jobs.get(id).cloned() else {
            self.error(&format!("fg: {query}: no such job"));
            return Ok(1);
        };
        let mut line = job.command.clone();
        line.push('\n');
        let _ = os::write_all(1, line.as_bytes());

        if let Some(j) = self.jobs.get_mut(id) {
            j.state = JobState::Running;
            j.notified = false;
        }
        self.jobs.mark_current(id);

        if self.terminal.is_some() && job.pgid > 0 {
            self.give_terminal_to(job.pgid);
        }
        if matches!(job.state, JobState::Stopped(_)) && job.pgid > 0 {
            let _ = process::kill(-job.pgid, SIGCONT);
        }

        let remaining_pids: Vec<i32> = job
            .pids
            .iter()
            .copied()
            .filter(|p| self.jobs.recorded_pid_status(*p).is_none())
            .collect();

        if remaining_pids.is_empty() {
            self.reclaim_terminal();
            let code = match job.state {
                JobState::Done(c) => c,
                _ => 0,
            };
            self.jobs.remove(id);
            self.status = code;
            return Ok(code);
        }

        // Wait until the job completes or stops again.
        let mut last_code = 0;
        let mut stopped = None;
        let mut left = remaining_pids.len();
        while left > 0 {
            let wait_target = if job.pgid > 0 { -job.pgid } else { -1 };
            match process::waitpid(wait_target, WUNTRACED) {
                Ok(Some((pid, status))) => {
                    let pid_i32 = pid as i32;
                    if let Some(sig) = status.stopped_signal() {
                        stopped = Some(sig);
                        let _ = self.jobs.update_pid(pid_i32, status);
                        break;
                    }
                    if status.continued() {
                        continue;
                    }
                    let _ = self.jobs.update_pid(pid_i32, status);
                    if remaining_pids.contains(&pid_i32) {
                        last_code = status.shell_code();
                        left -= 1;
                    }
                }
                Ok(None) => continue,
                Err(Errno::EINTR) => {
                    if let Err(flow) = self.run_pending_traps() {
                        self.reclaim_terminal();
                        return Err(flow);
                    }
                }
                Err(Errno::ECHILD) => break,
                Err(e) => {
                    self.reclaim_terminal();
                    return Err(self.fatal(&format!("fg: {e}"), 1));
                }
            }
        }
        self.reclaim_terminal();

        if let Some(sig) = stopped {
            if let Some(j) = self.jobs.get(id) {
                os::warn(&self.jobs.format_job(j));
            }
            self.status = 128 + sig;
            return Ok(128 + sig);
        }

        let final_code = job
            .pids
            .last()
            .and_then(|p| self.jobs.recorded_pid_status(*p))
            .unwrap_or(last_code);
        self.jobs.remove(id);
        self.status = final_code;
        Ok(final_code)
    }

    /// Resume a stopped job in the background (`bg`).
    pub fn background_job(&mut self, spec: Option<&str>) -> Exec<i32> {
        let query = spec.unwrap_or("%+");
        let id = match self.jobs.resolve(query) {
            Ok(id) => id,
            Err(msg) => {
                self.error(&format!("bg: {msg}"));
                return Ok(1);
            }
        };
        let Some(job) = self.jobs.get(id).cloned() else {
            self.error(&format!("bg: {query}: no such job"));
            return Ok(1);
        };
        if job.pgid > 0
            && let Err(e) = process::kill(-job.pgid, SIGCONT)
        {
            self.error(&format!("bg: {e}"));
            return Ok(1);
        }
        if let Some(j) = self.jobs.get_mut(id) {
            j.state = JobState::Running;
            j.notified = true;
        }
        self.jobs.mark_current(id);
        let msg = format!(
            "[{}]{} {} &\n",
            job.id,
            self.jobs.marker(job.id),
            job.command
        );
        let _ = os::write_all(1, msg.as_bytes());
        Ok(0)
    }

    /// Wait for background jobs or process identifiers (`wait`).
    pub fn wait_jobs(&mut self, specs: &[String]) -> Exec<i32> {
        let _ = self.jobs.reap();
        if specs.is_empty() {
            while self
                .jobs
                .list()
                .iter()
                .any(|j| matches!(j.state, JobState::Running))
            {
                match process::wait_any(0) {
                    Ok(Some((pid, status))) => {
                        let _ = self.jobs.update_pid(pid as i32, status);
                    }
                    Ok(None) => continue,
                    Err(Errno::EINTR) => {
                        self.run_pending_traps()?;
                    }
                    Err(Errno::ECHILD) => break,
                    Err(e) => return Err(self.fatal(&format!("wait: {e}"), 1)),
                }
            }
            let done_ids: Vec<usize> = self
                .jobs
                .list()
                .iter()
                .filter(|j| matches!(j.state, JobState::Done(_)))
                .map(|j| j.id)
                .collect();
            for id in done_ids {
                self.jobs.remove(id);
            }
            return Ok(0);
        }

        let mut last_code = 0;
        for spec in specs {
            if spec.starts_with('%') {
                let id = match self.jobs.resolve(spec) {
                    Ok(id) => id,
                    Err(msg) => {
                        self.error(&format!("wait: {msg}"));
                        last_code = 127;
                        continue;
                    }
                };
                loop {
                    let Some(job) = self.jobs.get(id).cloned() else {
                        last_code = 127;
                        break;
                    };
                    match job.state {
                        JobState::Done(code) => {
                            last_code = code;
                            self.jobs.remove(id);
                            break;
                        }
                        JobState::Stopped(sig) => {
                            last_code = 128 + sig;
                            break;
                        }
                        JobState::Running => match process::wait_any(WUNTRACED) {
                            Ok(Some((pid, status))) => {
                                let _ = self.jobs.update_pid(pid as i32, status);
                            }
                            Ok(None) => continue,
                            Err(Errno::EINTR) => {
                                self.run_pending_traps()?;
                            }
                            Err(Errno::ECHILD) => {
                                self.jobs.remove(id);
                                last_code = 0;
                                break;
                            }
                            Err(e) => return Err(self.fatal(&format!("wait: {e}"), 1)),
                        },
                    }
                }
            } else {
                let Ok(pid) = spec.parse::<i32>() else {
                    self.error(&format!("wait: {spec}: not a pid or job spec"));
                    last_code = 2;
                    continue;
                };
                if let Some(code) = self.jobs.recorded_pid_status(pid) {
                    last_code = code;
                    if let Some(id) = self.jobs.find_by_pid(pid) {
                        if matches!(self.jobs.get(id).map(|j| j.state), Some(JobState::Done(_))) {
                            self.jobs.remove(id);
                        }
                    } else {
                        self.jobs.evict_pid_status(pid);
                    }
                    continue;
                }
                loop {
                    match process::waitpid(pid, 0) {
                        Ok(Some((done_pid, status))) => {
                            let done_pid = done_pid as i32;
                            let code = status.shell_code();
                            let _ = self.jobs.update_pid(done_pid, status);
                            if let Some(id) = self.jobs.find_by_pid(done_pid) {
                                if matches!(
                                    self.jobs.get(id).map(|j| j.state),
                                    Some(JobState::Done(_))
                                ) {
                                    self.jobs.remove(id);
                                }
                            } else {
                                self.jobs.evict_pid_status(done_pid);
                            }
                            last_code = code;
                            break;
                        }
                        Ok(None) => continue,
                        Err(Errno::EINTR) => {
                            self.run_pending_traps()?;
                        }
                        Err(Errno::ECHILD) => {
                            last_code = if let Some(code) = self.jobs.recorded_pid_status(pid) {
                                if let Some(id) = self.jobs.find_by_pid(pid) {
                                    if matches!(
                                        self.jobs.get(id).map(|j| j.state),
                                        Some(JobState::Done(_))
                                    ) {
                                        self.jobs.remove(id);
                                    }
                                } else {
                                    self.jobs.evict_pid_status(pid);
                                }
                                code
                            } else {
                                127
                            };
                            break;
                        }
                        Err(e) => return Err(self.fatal(&format!("wait: {e}"), 1)),
                    }
                }
            }
        }
        Ok(last_code)
    }

    /// Send a signal to process identifiers or job specifications (`kill`).
    pub fn send_signal(&mut self, sig: i32, targets: &[String]) -> Exec<i32> {
        let mut status = 0;
        for target in targets {
            if target.starts_with('%') {
                match self.jobs.resolve(target) {
                    Ok(id) => {
                        if let Some(job) = self.jobs.get(id).cloned() {
                            let res = if job.pgid > 0 {
                                process::kill(-job.pgid, sig)
                            } else {
                                let mut first_err = Ok(());
                                for &pid in &job.pids {
                                    if let Err(e) = process::kill(pid, sig)
                                        && first_err.is_ok()
                                    {
                                        first_err = Err(e);
                                    }
                                }
                                first_err
                            };
                            if let Err(e) = res {
                                self.error(&format!("kill: {target}: {e}"));
                                status = 1;
                            } else if sig == SIGCONT
                                && let Some(j) = self.jobs.get_mut(id)
                            {
                                j.state = JobState::Running;
                            }
                        }
                    }
                    Err(msg) => {
                        self.error(&format!("kill: {msg}"));
                        status = 1;
                    }
                }
            } else {
                match target.parse::<i32>() {
                    Ok(pid) => {
                        if let Err(e) = process::kill(pid, sig) {
                            self.error(&format!("kill: {target}: {e}"));
                            status = 1;
                        }
                    }
                    Err(_) => {
                        self.error(&format!(
                            "kill: {target}: arguments must be process or job IDs"
                        ));
                        status = 1;
                    }
                }
            }
        }
        Ok(status)
    }

    /// Reap completed jobs and print status notifications before a prompt.
    pub fn notify_jobs(&mut self) -> Result<(), String> {
        let _ = self.jobs.reap()?;
        let mut to_notify = Vec::new();
        let mut done_ids = Vec::new();
        for job in self.jobs.list() {
            if !job.notified && matches!(job.state, JobState::Done(_) | JobState::Stopped(_)) {
                to_notify.push((job.id, self.jobs.format_job(job)));
            }
            if matches!(job.state, JobState::Done(_)) {
                done_ids.push(job.id);
            }
        }
        for (id, line) in to_notify {
            os::warn(&line);
            if let Some(job) = self.jobs.get_mut(id) {
                job.notified = true;
            }
        }
        for id in done_ids {
            self.jobs.remove(id);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_table_specs_and_current_previous() {
        let mut jobs = Jobs::default();
        assert!(jobs.is_empty());
        assert!(jobs.resolve("%+").is_err());

        let j1 = jobs.add(100, vec![100], "sleep 10".into(), JobState::Running);
        let j2 = jobs.add(
            200,
            vec![200],
            "cat /dev/zero".into(),
            JobState::Stopped(SIGTSTP),
        );
        assert_eq!((j1, j2), (1, 2));
        assert!(jobs.has_stopped());
        assert_eq!(jobs.current(), Some(2));
        assert_eq!(jobs.previous(), Some(1));
        assert_eq!(jobs.resolve("%+"), Ok(2));
        assert_eq!(jobs.resolve("%%"), Ok(2));
        assert_eq!(jobs.resolve("%-"), Ok(1));
        assert_eq!(jobs.resolve("%1"), Ok(1));
        assert_eq!(jobs.resolve("2"), Ok(2));
        assert_eq!(jobs.resolve("%sleep"), Ok(1));
        assert_eq!(jobs.resolve("%?zero"), Ok(2));
        assert!(jobs.resolve("%missing").is_err());

        jobs.remove(2);
        assert_eq!(jobs.current(), Some(1));
        assert_eq!(jobs.previous(), None);
        assert!(!jobs.has_stopped());
    }

    #[test]
    fn pid_statuses_evicted_on_reuse_remove_and_bounded_for_orphans() {
        let mut jobs = Jobs::default();

        // Adding a job with a recycled pid clears any stale status for that pid.
        jobs.record_pid_status(100, 42);
        assert_eq!(jobs.recorded_pid_status(100), Some(42));
        let j1 = jobs.add(100, vec![100, 101], "cmd".into(), JobState::Running);
        assert_eq!(jobs.recorded_pid_status(100), None);

        // Removing a finished job evicts all of its stage pids from pid_statuses.
        jobs.record_pid_status(100, 0);
        jobs.record_pid_status(101, 7);
        assert_eq!(jobs.recorded_pid_status(100), Some(0));
        assert_eq!(jobs.recorded_pid_status(101), Some(7));
        jobs.remove(j1);
        assert_eq!(jobs.recorded_pid_status(100), None);
        assert_eq!(jobs.recorded_pid_status(101), None);

        // Active job pids are preserved while stale unowned orphan entries are bounded.
        let active = jobs.add(5000, vec![5000], "active".into(), JobState::Running);
        jobs.record_pid_status(5000, 3);
        for pid in 1..=400 {
            jobs.record_pid_status(pid, pid % 128);
        }
        assert_eq!(jobs.recorded_pid_status(5000), Some(3));
        assert_eq!(jobs.recorded_pid_status(400), Some(400 % 128));
        assert_eq!(jobs.recorded_pid_status(1), None);
        assert!(jobs.pid_statuses.len() <= 257);
        jobs.remove(active);
        assert_eq!(jobs.recorded_pid_status(5000), None);
    }
}
