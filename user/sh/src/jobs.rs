//! Job table, process groups, and terminal foreground management.
//!
//! Owned by Track 5. Job control methods return explicit errors until
//! implemented.

use fe_ulib::prelude::*;

use crate::shell::{Exec, Shell};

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

/// Table of active background and stopped jobs.
#[derive(Debug, Default)]
pub struct Jobs {
    jobs: Vec<Job>,
    current: Option<usize>,
    previous: Option<usize>,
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

    /// Resolve a job specification such as `%1`, `%+`, `%-`, or `%prefix` to
    /// its 1-based job id.
    pub fn resolve(&self, spec: &str) -> Result<usize, String> {
        let _ = spec;
        Err("job control is not implemented yet".into())
    }

    /// Poll child processes without blocking and return jobs that changed
    /// state.
    pub fn reap(&mut self) -> Result<Vec<Job>, String> {
        Err("job control is not implemented yet".into())
    }
}

impl Shell {
    /// Configure process group and controlling terminal ownership for
    /// interactive job control.
    pub fn init_job_control(&mut self) -> Result<(), String> {
        Err("job control is not implemented yet".into())
    }

    /// Resume a job in the foreground (`fg`).
    pub fn foreground_job(&mut self, spec: Option<&str>) -> Exec<i32> {
        let _ = spec;
        Err(self.fatal("fg: job control is not implemented yet", 1))
    }

    /// Resume a stopped job in the background (`bg`).
    pub fn background_job(&mut self, spec: Option<&str>) -> Exec<i32> {
        let _ = spec;
        Err(self.fatal("bg: job control is not implemented yet", 1))
    }

    /// Wait for background jobs or process identifiers (`wait`).
    pub fn wait_jobs(&mut self, specs: &[String]) -> Exec<i32> {
        let _ = specs;
        Err(self.fatal("wait: job control is not implemented yet", 1))
    }

    /// Send a signal to process identifiers or job specifications (`kill`).
    pub fn send_signal(&mut self, sig: i32, targets: &[String]) -> Exec<i32> {
        let _ = (sig, targets);
        Err(self.fatal("kill: job control is not implemented yet", 1))
    }

    /// Reap completed jobs and print status notifications before a prompt.
    pub fn notify_jobs(&mut self) -> Result<(), String> {
        Err("job control is not implemented yet".into())
    }
}
