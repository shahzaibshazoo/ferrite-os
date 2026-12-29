//! Starting programs, waiting for them and the identity of this process.
//!
//! [`Command`] follows `std::process::Command`, with what Ferrite adds: extra
//! descriptors by number, user and group, sessions, process groups and the
//! controlling terminal.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use crate::abi::fs::open;
use crate::abi::process::{
    FdMap, KEEP_ID, SIGKILL, SPAWN_FOREGROUND, SPAWN_NEW_PGROUP, SPAWN_NEW_SESSION, WaitStatus,
    signal_name,
};
use crate::fs::File;
use crate::io::{self, PipeReader, PipeWriter, Read, Write};
use crate::poll::{AsFd, OwnedFd, POLLIN, PollFd, RawFd};
use crate::{Errno, Result, back};

pub use crate::abi::process::{WNOHANG, WUNTRACED};

/// Where programs are looked for when `PATH` is not set.
const DEFAULT_PATH: &str = "/bin";

/// What the back end needs to start a program.
pub(crate) struct SpawnSpec<'a> {
    pub path: &'a str,
    pub argv: &'a [String],
    pub env: &'a [String],
    pub fds: &'a [FdMap],
    pub cwd: &'a str,
    pub uid: u32,
    pub gid: u32,
    pub groups: &'a [u32],
    pub flags: u32,
    pub ctty: i32,
    pub pgid: i32,
}

/// What a standard stream of a child is connected to.
#[derive(Debug)]
pub enum Stdio {
    /// The same as the caller's.
    Inherit,
    /// `/dev/null`.
    Null,
    /// A new pipe, whose other end appears in the [`Child`].
    Piped,
    /// A descriptor that stays the caller's. It must be open when the child is
    /// started.
    Fd(RawFd),
    /// A descriptor that the [`Command`] owns.
    Owned(OwnedFd),
}

impl Stdio {
    /// The same as the caller's.
    pub fn inherit() -> Stdio {
        Stdio::Inherit
    }
    /// `/dev/null`.
    pub fn null() -> Stdio {
        Stdio::Null
    }
    /// A new pipe.
    pub fn piped() -> Stdio {
        Stdio::Piped
    }
}

macro_rules! stdio_from {
    ($($source:ty),*) => {$(
        impl From<$source> for Stdio {
            fn from(source: $source) -> Stdio {
                Stdio::Owned(OwnedFd::from(source))
            }
        }
    )*};
}
stdio_from!(
    File,
    PipeReader,
    PipeWriter,
    ChildStdin,
    ChildStdout,
    ChildStderr
);

impl From<OwnedFd> for Stdio {
    fn from(fd: OwnedFd) -> Stdio {
        Stdio::Owned(fd)
    }
}

/// A program to be started. See `std::process::Command`.
///
/// The child gets the three standard streams and the descriptors named with
/// [`Command::fd`], nothing else.
#[derive(Debug)]
pub struct Command {
    program: String,
    arg0: Option<String>,
    args: Vec<String>,
    env_clear: bool,
    /// `None` removes a variable.
    env_changes: BTreeMap<String, Option<String>>,
    cwd: Option<String>,
    stdin: Option<Stdio>,
    stdout: Option<Stdio>,
    stderr: Option<Stdio>,
    fds: Vec<FdMap>,
    uid: Option<u32>,
    gid: Option<u32>,
    groups: Vec<u32>,
    new_session: bool,
    ctty: Option<RawFd>,
    pgroup: Option<i32>,
    foreground: bool,
}

/// Which standard streams default to what, depending on how the child is run.
#[derive(Clone, Copy)]
enum Run {
    Attached,
    Captured,
}

impl Command {
    /// Run `program`, found through `PATH` unless it contains a slash.
    pub fn new(program: &str) -> Command {
        Command {
            program: program.into(),
            arg0: None,
            args: Vec::new(),
            env_clear: false,
            env_changes: BTreeMap::new(),
            cwd: None,
            stdin: None,
            stdout: None,
            stderr: None,
            fds: Vec::new(),
            uid: None,
            gid: None,
            groups: Vec::new(),
            new_session: false,
            ctty: None,
            pgroup: None,
            foreground: false,
        }
    }

    /// Add an argument.
    pub fn arg(&mut self, arg: impl AsRef<str>) -> &mut Command {
        self.args.push(arg.as_ref().into());
        self
    }

    /// Add several arguments.
    pub fn args<I>(&mut self, args: I) -> &mut Command
    where
        I: IntoIterator,
        I::Item: AsRef<str>,
    {
        for a in args {
            self.arg(a);
        }
        self
    }

    /// The name the program sees as its first argument, for example `-sh`.
    pub fn arg0(&mut self, arg0: impl AsRef<str>) -> &mut Command {
        self.arg0 = Some(arg0.as_ref().into());
        self
    }

    /// Set a variable for the child.
    pub fn env(&mut self, name: impl AsRef<str>, value: impl AsRef<str>) -> &mut Command {
        self.env_changes
            .insert(name.as_ref().into(), Some(value.as_ref().into()));
        self
    }

    /// Set several variables.
    pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Command
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        for (k, v) in vars {
            self.env(k, v);
        }
        self
    }

    /// Do not give the child this variable.
    pub fn env_remove(&mut self, name: impl AsRef<str>) -> &mut Command {
        self.env_changes.insert(name.as_ref().into(), None);
        self
    }

    /// Start the child with only the variables set on this command.
    pub fn env_clear(&mut self) -> &mut Command {
        self.env_clear = true;
        self.env_changes.clear();
        self
    }

    /// The working directory of the child. A relative program path is still
    /// found from the caller's directory.
    pub fn current_dir(&mut self, dir: impl AsRef<str>) -> &mut Command {
        self.cwd = Some(dir.as_ref().into());
        self
    }

    /// Standard input of the child.
    pub fn stdin(&mut self, stdio: impl Into<Stdio>) -> &mut Command {
        self.stdin = Some(stdio.into());
        self
    }

    /// Standard output of the child.
    pub fn stdout(&mut self, stdio: impl Into<Stdio>) -> &mut Command {
        self.stdout = Some(stdio.into());
        self
    }

    /// Standard error of the child.
    pub fn stderr(&mut self, stdio: impl Into<Stdio>) -> &mut Command {
        self.stderr = Some(stdio.into());
        self
    }

    /// Give the caller's descriptor `parent` to the child as number
    /// `child_fd`. It must still be open when the child is started. Numbers 0,
    /// 1 and 2 replace the standard streams.
    pub fn fd(&mut self, child_fd: RawFd, parent: &impl AsFd) -> &mut Command {
        self.fds.retain(|m| m.child != child_fd);
        self.fds.push(FdMap {
            parent: parent.as_raw_fd(),
            child: child_fd,
        });
        self
    }

    /// Run as this user. Root only.
    pub fn uid(&mut self, uid: u32) -> &mut Command {
        self.uid = Some(uid);
        self
    }

    /// Run with this group. Root only.
    pub fn gid(&mut self, gid: u32) -> &mut Command {
        self.gid = Some(gid);
        self
    }

    /// Run with these supplementary groups. Root only.
    pub fn groups(&mut self, groups: &[u32]) -> &mut Command {
        self.groups.clear();
        self.groups.extend_from_slice(groups);
        self
    }

    /// Make the child the leader of a new session.
    pub fn new_session(&mut self) -> &mut Command {
        self.new_session = true;
        self
    }

    /// Start a new session whose controlling terminal is the child's
    /// descriptor `child_fd`, usually 0.
    pub fn controlling_terminal(&mut self, child_fd: RawFd) -> &mut Command {
        self.ctty = Some(child_fd);
        self.new_session()
    }

    /// Put the child into a process group. 0 starts a new one led by the child.
    pub fn process_group(&mut self, pgid: i32) -> &mut Command {
        self.pgroup = Some(pgid);
        self
    }

    /// Make the child's process group the foreground group of its terminal.
    pub fn foreground(&mut self, yes: bool) -> &mut Command {
        self.foreground = yes;
        self
    }

    /// The program as given to [`Command::new`].
    pub fn get_program(&self) -> &str {
        &self.program
    }

    /// The arguments after the program name.
    pub fn get_args(&self) -> impl Iterator<Item = &str> {
        self.args.iter().map(String::as_str)
    }

    fn environment(&self) -> Result<BTreeMap<String, String>> {
        let mut env: BTreeMap<String, String> = if self.env_clear {
            BTreeMap::new()
        } else {
            crate::env::vars().collect()
        };
        for (name, value) in &self.env_changes {
            match value {
                Some(v) if crate::env::valid_name(name) && !v.contains('\0') => {
                    env.insert(name.clone(), v.clone());
                }
                Some(_) => return Err(Errno::EINVAL),
                None => {
                    env.remove(name);
                }
            }
        }
        Ok(env)
    }

    /// Start the program. It inherits the standard streams unless told
    /// otherwise.
    pub fn spawn(&mut self) -> Result<Child> {
        self.start(Run::Attached)
    }

    /// Start the program and wait for it.
    pub fn status(&mut self) -> Result<ExitStatus> {
        self.spawn()?.wait()
    }

    /// Start the program, collect its output and wait for it. Unless told
    /// otherwise, input is empty and output and errors are captured.
    pub fn output(&mut self) -> Result<Output> {
        self.start(Run::Captured)?.wait_with_output()
    }

    fn start(&mut self, run: Run) -> Result<Child> {
        let env = self.environment()?;
        let path = find_program(&self.program, env.get("PATH").map(String::as_str))?;
        let env: Vec<String> = env.iter().map(|(k, v)| alloc::format!("{k}={v}")).collect();
        let mut argv = Vec::with_capacity(self.args.len() + 1);
        argv.push(self.arg0.clone().unwrap_or_else(|| self.program.clone()));
        argv.extend_from_slice(&self.args);

        let mut fds: Vec<FdMap> = Vec::new();
        // Descriptors that only have to live until the child has them.
        let mut hold: Vec<OwnedFd> = Vec::new();
        let mut ours: [Option<OwnedFd>; 3] = [None, None, None];
        let streams = [&self.stdin, &self.stdout, &self.stderr];
        for (number, (stream, mine)) in streams.iter().zip(&mut ours).enumerate() {
            let child = number as RawFd;
            if self.fds.iter().any(|m| m.child == child) {
                continue;
            }
            let fallback = match (run, number) {
                (Run::Attached, _) => Stdio::Inherit,
                (Run::Captured, 0) => Stdio::Null,
                (Run::Captured, _) => Stdio::Piped,
            };
            let parent = match stream.as_ref().unwrap_or(&fallback) {
                Stdio::Inherit => {
                    // A stream the caller does not have, the child lacks too.
                    if back::fdflags(child, 0, 0).is_err() {
                        continue;
                    }
                    child
                }
                Stdio::Null => {
                    let null = back::open("/dev/null", open::READ | open::WRITE, 0)?;
                    hold.push(OwnedFd::new(null));
                    null
                }
                Stdio::Piped => {
                    let (read, write) = back::pipe(0)?;
                    let (theirs, kept) = if number == 0 {
                        (read, write)
                    } else {
                        (write, read)
                    };
                    hold.push(OwnedFd::new(theirs));
                    *mine = Some(OwnedFd::new(kept));
                    theirs
                }
                Stdio::Fd(fd) => *fd,
                Stdio::Owned(fd) => fd.as_raw_fd(),
            };
            fds.push(FdMap { parent, child });
        }
        fds.extend_from_slice(&self.fds);

        let mut flags = 0;
        if self.new_session {
            flags |= SPAWN_NEW_SESSION;
        } else if self.pgroup == Some(0) {
            flags |= SPAWN_NEW_PGROUP;
        }
        if self.foreground {
            flags |= SPAWN_FOREGROUND;
        }
        // What we have printed comes before what the child prints, however it
        // was given our output.
        if fds.iter().any(|m| matches!(m.parent, 1 | 2)) {
            io::stdio::flush_stdout();
        }
        let pid = back::spawn(&SpawnSpec {
            path: &path,
            argv: &argv,
            env: &env,
            fds: &fds,
            cwd: self.cwd.as_deref().unwrap_or(""),
            uid: self.uid.unwrap_or(KEEP_ID),
            gid: self.gid.unwrap_or(KEEP_ID),
            groups: &self.groups,
            flags,
            ctty: self.ctty.unwrap_or(-1),
            pgid: if self.new_session {
                0
            } else {
                self.pgroup.unwrap_or(0)
            },
        })?;
        let [stdin, stdout, stderr] = ours;
        Ok(Child {
            pid,
            status: None,
            stdin: stdin.map(ChildStdin),
            stdout: stdout.map(ChildStdout),
            stderr: stderr.map(ChildStderr),
        })
    }
}

/// Look a program up as a shell does: a name with a slash is used as it is,
/// anything else is searched for in `path`, which is `PATH` of the child.
pub fn find_program(program: &str, path: Option<&str>) -> Result<String> {
    if program.is_empty() {
        return Err(Errno::ENOENT);
    }
    if program.contains('/') {
        return Ok(program.into());
    }
    let mut found_but_refused = false;
    for dir in path.unwrap_or(DEFAULT_PATH).split(':') {
        let dir = if dir.is_empty() { "." } else { dir };
        let candidate = crate::path::join(dir, program);
        match crate::fs::metadata(&candidate) {
            Ok(m) if m.is_file() && m.mode() & 0o111 != 0 => return Ok(candidate),
            Ok(m) if m.is_file() => found_but_refused = true,
            _ => {}
        }
    }
    Err(if found_but_refused {
        Errno::EACCES
    } else {
        Errno::ENOENT
    })
}

/// A started program. Dropping it neither stops nor collects the program.
#[derive(Debug)]
pub struct Child {
    pid: i32,
    status: Option<ExitStatus>,
    /// The writing end of the child's input, with [`Stdio::Piped`].
    pub stdin: Option<ChildStdin>,
    /// The reading end of the child's output, with [`Stdio::Piped`].
    pub stdout: Option<ChildStdout>,
    /// The reading end of the child's errors, with [`Stdio::Piped`].
    pub stderr: Option<ChildStderr>,
}

/// The output of a finished program.
#[derive(Debug, Clone)]
pub struct Output {
    /// How it ended.
    pub status: ExitStatus,
    /// What it wrote to standard output.
    pub stdout: Vec<u8>,
    /// What it wrote to standard error.
    pub stderr: Vec<u8>,
}

impl Child {
    /// The process number.
    pub fn id(&self) -> u32 {
        self.pid as u32
    }

    /// Close the child's input and wait until it has ended. Signals do not
    /// interrupt the wait, use [`waitpid`] if they should.
    pub fn wait(&mut self) -> Result<ExitStatus> {
        drop(self.stdin.take());
        loop {
            if let Some(status) = self.status {
                return Ok(status);
            }
            match back::waitpid(self.pid, 0) {
                Ok(Some((_, status))) => self.status = Some(ExitStatus(status)),
                Ok(None) | Err(Errno::EINTR) => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// The exit status if the child has ended, without waiting.
    pub fn try_wait(&mut self) -> Result<Option<ExitStatus>> {
        if self.status.is_none()
            && let Some((_, status)) = back::waitpid(self.pid, WNOHANG)?
        {
            self.status = Some(ExitStatus(status));
        }
        Ok(self.status)
    }

    /// Send `SIGKILL`. Does nothing if the child has already been waited for.
    pub fn kill(&mut self) -> Result<()> {
        if self.status.is_some() {
            // The number may belong to another process by now.
            return Ok(());
        }
        back::kill(self.pid, SIGKILL)
    }

    /// Close the input, read output and errors to their ends and wait.
    pub fn wait_with_output(mut self) -> Result<Output> {
        drop(self.stdin.take());
        let mut out = Vec::new();
        let mut err = Vec::new();
        collect(
            [
                self.stdout.as_ref().map(|s| s.0.as_raw_fd()),
                self.stderr.as_ref().map(|s| s.0.as_raw_fd()),
            ],
            [&mut out, &mut err],
        )?;
        let status = self.wait()?;
        Ok(Output {
            status,
            stdout: out,
            stderr: err,
        })
    }
}

/// Read two pipes at once, so that the child never blocks on the one we are
/// not reading.
fn collect(fds: [Option<RawFd>; 2], into: [&mut Vec<u8>; 2]) -> Result<()> {
    // The pipes that have not ended yet, with where their bytes go.
    let mut open: Vec<(RawFd, &mut Vec<u8>)> = fds
        .into_iter()
        .zip(into)
        .filter_map(|(fd, into)| Some((fd?, into)))
        .collect();
    let mut chunk = alloc::vec![0; 16 * 1024];
    while !open.is_empty() {
        let mut polls: Vec<PollFd> = open
            .iter()
            .map(|(fd, _)| crate::poll::pollfd(fd, POLLIN))
            .collect();
        match crate::poll::poll(&mut polls, None) {
            Ok(_) => {}
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e),
        }
        // From the back, so that removing one keeps the earlier positions.
        for (at, poll) in polls.iter().enumerate().rev() {
            if poll.revents == 0 {
                continue;
            }
            match back::read(poll.fd, &mut chunk) {
                Ok(0) => {
                    open.remove(at);
                }
                Ok(n) => {
                    let target = &mut open[at].1;
                    target.try_reserve(n).map_err(|_| Errno::ENOMEM)?;
                    target.extend_from_slice(&chunk[..n]);
                }
                Err(Errno::EINTR | Errno::EAGAIN) => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

/// How a program ended, or why it paused.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ExitStatus(WaitStatus);

impl ExitStatus {
    /// Ended with code 0.
    pub fn success(&self) -> bool {
        self.0 == WaitStatus::Exited(0)
    }
    /// The exit code, if the program ended by itself.
    pub fn code(&self) -> Option<i32> {
        match self.0 {
            WaitStatus::Exited(c) => Some(c.into()),
            _ => None,
        }
    }
    /// The signal that killed the program.
    pub fn signal(&self) -> Option<i32> {
        match self.0 {
            WaitStatus::Killed(s) => Some(s),
            _ => None,
        }
    }
    /// The signal that stopped the program, only with [`WUNTRACED`].
    pub fn stopped_signal(&self) -> Option<i32> {
        match self.0 {
            WaitStatus::Stopped(s) => Some(s),
            _ => None,
        }
    }
    /// The program was continued, only with [`WUNTRACED`].
    pub fn continued(&self) -> bool {
        self.0 == WaitStatus::Continued
    }
    /// The number a shell shows in `$?`.
    pub fn shell_code(&self) -> i32 {
        self.0.shell_code()
    }
    /// The kernel's value.
    pub fn status(&self) -> WaitStatus {
        self.0
    }
}

impl fmt::Display for ExitStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            WaitStatus::Exited(c) => write!(f, "exit status: {c}"),
            WaitStatus::Killed(s) => write!(f, "signal: {s} ({})", signal_name(s)),
            WaitStatus::Stopped(s) => write!(f, "stopped by signal: {s} ({})", signal_name(s)),
            WaitStatus::Continued => f.write_str("continued"),
        }
    }
}

impl fmt::Debug for ExitStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ExitStatus({:?})", self.0)
    }
}

macro_rules! child_pipe {
    ($name:ident) => {
        impl AsFd for $name {
            fn as_raw_fd(&self) -> RawFd {
                self.0.as_raw_fd()
            }
        }
        impl From<$name> for OwnedFd {
            fn from(pipe: $name) -> OwnedFd {
                pipe.0
            }
        }
    };
}

/// The writing end of a child's standard input.
#[derive(Debug)]
pub struct ChildStdin(OwnedFd);
child_pipe!(ChildStdin);

impl Write for ChildStdin {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        back::write(self.0.as_raw_fd(), buf)
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// The reading end of a child's standard output.
#[derive(Debug)]
pub struct ChildStdout(OwnedFd);
child_pipe!(ChildStdout);

impl Read for ChildStdout {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        back::read(self.0.as_raw_fd(), buf)
    }
}

/// The reading end of a child's standard error.
#[derive(Debug)]
pub struct ChildStderr(OwnedFd);
child_pipe!(ChildStderr);

impl Read for ChildStderr {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        back::read(self.0.as_raw_fd(), buf)
    }
}

/// End the program. Standard output is flushed, destructors do not run.
pub fn exit(code: i32) -> ! {
    back::exit(crate::exit::finish(code))
}

/// The end of [`entry!`](crate::entry) on the laptop, after `run_host` has
/// already flushed.
#[doc(hidden)]
pub fn exit_without_cleanup(code: i32) -> ! {
    back::exit(code)
}

/// End the program at once with code 134, without flushing anything.
pub fn abort() -> ! {
    back::exit_now(134)
}

/// The number of this process.
pub fn id() -> u32 {
    back::getpid() as u32
}

/// The number of the parent process.
pub fn parent_id() -> u32 {
    back::getppid() as u32
}

/// Send a signal. A negative `pid` names a process group, signal 0 only checks
/// that the target exists.
pub fn kill(pid: i32, signal: i32) -> Result<()> {
    back::kill(pid, signal)
}

/// Wait for a child (`pid` -1: any child) and return what happened to it.
/// `None` only with [`WNOHANG`] when there is nothing to report. A signal set
/// to notify interrupts the wait with `EINTR`.
///
/// A child collected here is gone: its [`Child::wait`] then gives `ECHILD`.
pub fn waitpid(pid: i32, options: u32) -> Result<Option<(u32, ExitStatus)>> {
    Ok(back::waitpid(pid, options)?.map(|(pid, status)| (pid as u32, ExitStatus(status))))
}

/// [`waitpid`] for any child.
pub fn wait_any(options: u32) -> Result<Option<(u32, ExitStatus)>> {
    waitpid(-1, options)
}

/// Move a process to a process group. 0 means the caller.
pub fn setpgid(pid: i32, pgid: i32) -> Result<()> {
    back::setpgid(pid, pgid)
}

/// The process group of a process, 0 meaning the caller.
pub fn getpgid(pid: i32) -> Result<i32> {
    back::getpgid(pid)
}

/// Start a new session and return its number.
pub fn setsid() -> Result<i32> {
    back::setsid()
}

/// The user whose rights this process has.
pub fn getuid() -> u32 {
    back::getuid().0
}

/// The group whose rights this process has.
pub fn getgid() -> u32 {
    back::getuid().1
}

/// The user who started the program. It differs from [`getuid`] only in a
/// program with the set-user-id bit.
pub fn getruid() -> u32 {
    back::getruid().0
}

/// The group of the user who started the program.
pub fn getrgid() -> u32 {
    back::getruid().1
}

/// Change user and group, `u32::MAX` keeping one of them. Root only.
pub fn setuid(uid: u32, gid: u32) -> Result<()> {
    back::setuid(uid, gid)
}

/// Set the supplementary groups of this process. Root only.
pub fn set_groups(groups: &[u32]) -> Result<()> {
    back::set_groups(groups)
}

/// Change the priority, -10 to 10, lower running first. Lowering needs root.
pub fn set_priority(pid: i32, nice: i32) -> Result<()> {
    back::set_priority(pid, nice)
}

/// Set the scheduling class for `tid` (0 for calling thread).
///
/// `SCHED_REALTIME` requires root or membership in group `gpio` and enforces
/// bounded bandwidth (`budget_us` / `period_us` <= 80%).
pub fn set_sched(tid: i32, class: u32, budget_us: u32, period_us: u32) -> Result<()> {
    back::set_sched(tid, class, budget_us, period_us)
}

/// Issue a raw `IOCTL` on a file descriptor.
///
/// # Safety
/// `arg` must satisfy the ABI contract of `request` for the target device.
pub unsafe fn ioctl_raw(fd: RawFd, request: usize, arg: usize) -> Result<usize> {
    back::ioctl_raw(fd, request, arg)
}

/// Make descriptor `new` a copy of `old`, closing what `new` was.
pub fn dup2(old: &impl AsFd, new: RawFd) -> Result<()> {
    back::dup2(old.as_raw_fd(), new)
}

#[cfg(test)]
mod tests;
