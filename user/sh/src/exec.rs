//! Command execution engine, redirections, pipelines, and subshells.

use alloc::collections::BTreeMap;
use fe_ulib::abi::fs::FileType as AbiFileType;
use fe_ulib::fs::{self, File, OpenOptions};
use fe_ulib::io::{self, Read, Write};
use fe_ulib::poll::AsFd;
use fe_ulib::prelude::*;
use fe_ulib::process::{self, Child, Command as ProcCommand, Stdio};
use fe_ulib::signal::SIGKILL;
use fe_ulib::time::{self, Instant};
use fe_ulib::{Errno, path};
use fe_util::regex::{Flags, Regex};
use fe_util::text::shell::quote;

use crate::ast::*;
use crate::builtins;
use crate::os;
use crate::parse::Parser;
use crate::shell::{Exec, Flow, MAX_CALL_DEPTH, Opt, Options, SET_OPTIONS, Shell};
use crate::trap::TRAP_EXIT;
use crate::wire::{Reader, Wire};

/// Internal argument flag used when spawning a subshell copy of `/bin/sh`.
const SUBSHELL_FLAG: &str = "--ferrite-internal-subshell";
/// Magic header at the start of serialized subshell state.
const SUBSHELL_MAGIC: &[u8; 4] = b"FSH1";
/// Maximum serialized subshell payload accepted on startup.
const MAX_SUBSHELL_BYTES: usize = 32 << 20;
/// First descriptor number reserved for shell-private saved slots (matches
/// `os::FIRST_PRIVATE`).
const FIRST_PRIVATE_FD: i32 = 60;

/// Saved state of a single modified descriptor so it can be restored after a
/// command finishes.
struct SavedFd {
    target: i32,
    /// Private copy of the original descriptor, or `None` if `target` was
    /// closed before the redirection.
    saved: Option<i32>,
    /// True if `target` was tracked in `shell.fds.user` before the redirection.
    was_user: bool,
}

/// Collection of saved descriptors for a redirection group.
#[derive(Default)]
struct SavedFds {
    entries: Vec<SavedFd>,
}

impl SavedFds {
    fn contains(&self, fd: i32) -> bool {
        self.entries.iter().any(|e| e.target == fd)
    }

    fn save_once(&mut self, shell: &mut Shell, fd: i32) -> Result<(), Errno> {
        if self.contains(fd) {
            return Ok(());
        }
        let was_user = shell.fds.user.contains(&fd);
        let was_open = was_user || os::is_open(fd);
        let saved = if was_open {
            Some(shell.fds.save(fd)?)
        } else {
            None
        };
        self.entries.push(SavedFd {
            target: fd,
            saved,
            was_user,
        });
        Ok(())
    }

    fn restore(self, shell: &mut Shell) {
        let _ = io::stdout().flush();
        for entry in self.entries.into_iter().rev() {
            match entry.saved {
                Some(saved_fd) => {
                    let _ = os::dup2(saved_fd, entry.target);
                    shell.fds.release(saved_fd);
                    if entry.was_user {
                        shell.fds.user.insert(entry.target);
                    } else {
                        shell.fds.user.remove(&entry.target);
                    }
                }
                None => {
                    os::close(entry.target);
                    shell.fds.user.remove(&entry.target);
                }
            }
        }
    }
}

/// Temporarily overrides variables for a regular builtin without pushing a
/// `Vars` function scope so `local` still targets the enclosing function.
struct SavedTempVars {
    entries: Vec<(String, Option<crate::vars::Var>)>,
}

impl SavedTempVars {
    fn install(shell: &mut Shell, assigns: &[(String, String)]) -> Exec<Self> {
        let mut entries: Vec<(String, Option<crate::vars::Var>)> =
            Vec::with_capacity(assigns.len());
        for (name, val) in assigns {
            if !entries.iter().any(|(k, _)| k == name) {
                let prev = shell.vars.get(name).cloned();
                if prev.as_ref().is_some_and(|v| v.readonly) {
                    let guard = SavedTempVars { entries };
                    guard.restore(shell);
                    return Err(shell.fatal(&crate::vars::readonly_message(name), 1));
                }
                entries.push((name.clone(), prev));
            }
            if matches!(
                shell.vars.get(name).map(|v| &v.value),
                Some(crate::vars::Value::Array(_))
            ) {
                let _ = shell.vars.unset(name);
            }
            if let Err(msg) = shell.vars.set(name, val.clone()) {
                let guard = SavedTempVars { entries };
                guard.restore(shell);
                return Err(shell.fatal(&msg, 1));
            }
            shell.vars.set_exported(name, true);
        }
        Ok(SavedTempVars { entries })
    }

    fn restore(self, shell: &mut Shell) {
        for (name, old) in self.entries.into_iter().rev() {
            match old {
                None => {
                    let _ = shell.vars.unset(&name);
                }
                Some(var) => match var.value {
                    crate::vars::Value::Unset => {
                        let _ = shell.vars.unset(&name);
                        shell.vars.set_exported(&name, var.exported);
                    }
                    crate::vars::Value::Scalar(s) => {
                        let _ = shell.vars.unset(&name);
                        let _ = shell.vars.set(&name, s);
                        shell.vars.set_exported(&name, var.exported);
                    }
                    crate::vars::Value::Array(arr) => {
                        let _ = shell.vars.set_array(&name, arr);
                        shell.vars.set_exported(&name, var.exported);
                    }
                },
            }
        }
    }
}

/// True if `fd` is open for user redirections and is not an internal saved slot.
fn is_user_open_fd(shell: &Shell, fd: i32) -> bool {
    if fd < 0 {
        return false;
    }
    if fd >= FIRST_PRIVATE_FD && !shell.fds.user.contains(&fd) {
        return false;
    }
    os::is_open(fd)
}

/// True if the argument list passed to `exec` includes a command operand rather
/// than only options or redirections.
fn exec_has_command_operand(args: &[String]) -> bool {
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            return i + 1 < args.len();
        }
        if arg == "-a" {
            i += 2;
            continue;
        }
        if arg.starts_with('-') && arg.len() > 1 && arg[1..].chars().all(|c| matches!(c, 'c' | 'l'))
        {
            i += 1;
            continue;
        }
        return true;
    }
    false
}

/// Build an already-expanded word protected from splitting, globbing, and
/// further parameter or tilde expansion.
fn quoted_word(text: String) -> Word {
    Word {
        parts: vec![Part::Quoted(text)],
    }
}

/// Result of attempting to spawn a pipeline stage directly without a subshell.
type FastStageSpawn = Result<Child, (Option<Stdio>, Option<Stdio>)>;

/// How an external command lookup resolved.
enum ResolvedExternal {
    Path(String),
    NotFound,
    NotExecutable(String),
}

/// Intercept internal subshell worker invocations before normal CLI parsing.
///
/// Because Ferrite has `spawn` and no `fork`, subshells are executed by
/// re-spawning the shell binary with `SUBSHELL_FLAG` and a readable descriptor
/// carrying the serialized `wire` shell state and AST program.
pub fn maybe_run_subshell(args: &[String]) -> Option<i32> {
    if args.len() != 3 || args[1] != SUBSHELL_FLAG {
        return None;
    }
    let Ok(state_fd) = args[2].parse::<i32>() else {
        os::warn("sh: invalid internal subshell descriptor");
        return Some(2);
    };
    if state_fd < 3 {
        os::warn("sh: invalid internal subshell descriptor");
        return Some(2);
    }

    let bytes = match read_fd_all(state_fd, MAX_SUBSHELL_BYTES) {
        Ok(b) => b,
        Err(e) => {
            os::close(state_fd);
            os::warn(&format!("sh: subshell state read failed: {e}"));
            return Some(2);
        }
    };
    os::close(state_fd);

    let Some((mut shell, program)) = deserialize_subshell(&bytes) else {
        os::warn("sh: corrupt subshell state");
        return Some(2);
    };

    let result = shell.run_program(&program);
    let code = crate::finish_exec(&mut shell, result);
    shell.status = code;
    Some(shell.run_exit_trap())
}

fn read_fd_all(fd: i32, limit: usize) -> Result<Vec<u8>, Errno> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match os::read(fd, &mut buf) {
            Ok(0) => return Ok(out),
            Ok(n) => {
                if out.len().saturating_add(n) > limit {
                    return Err(Errno::ENOMEM);
                }
                out.extend_from_slice(&buf[..n]);
            }
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e),
        }
    }
}

fn serialize_subshell(shell: &Shell, program: &Program) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(SUBSHELL_MAGIC);
    shell.vars.save(&mut out);
    shell.functions.put(&mut out);
    shell.aliases.put(&mut out);
    shell.params.put(&mut out);
    shell.name.put(&mut out);
    // Clear Interactive and Monitor in subshells per POSIX.
    let mut sub_opts = shell.opts;
    sub_opts.set(Opt::Interactive, false);
    sub_opts.set(Opt::Monitor, false);
    sub_opts.0.put(&mut out);
    shell.status.put(&mut out);
    shell.last_background.put(&mut out);
    shell.pid.put(&mut out);
    shell.script.put(&mut out);
    shell.line.put(&mut out);
    shell.errexit_suppressed.put(&mut out);
    shell.traps.ignored_signals().put(&mut out);
    let open_fds: Vec<i32> = shell.fds.user.iter().copied().collect();
    open_fds.put(&mut out);
    program.put(&mut out);
    out
}

fn deserialize_subshell(bytes: &[u8]) -> Option<(Shell, Program)> {
    if bytes.len() < SUBSHELL_MAGIC.len() || &bytes[..SUBSHELL_MAGIC.len()] != SUBSHELL_MAGIC {
        return None;
    }
    let mut r = Reader::new(&bytes[SUBSHELL_MAGIC.len()..]);
    let mut shell = Shell::new("sh".into());
    shell.vars.restore(&mut r)?;
    shell.functions = Wire::get(&mut r)?;
    shell.aliases = Wire::get(&mut r)?;
    shell.params = Wire::get(&mut r)?;
    shell.name = Wire::get(&mut r)?;
    shell.opts = Options(u32::get(&mut r)?);
    shell.opts.set(Opt::Interactive, false);
    shell.opts.set(Opt::Monitor, false);
    shell.status = i32::get(&mut r)?;
    shell.last_background = Wire::get(&mut r)?;
    shell.pid = i32::get(&mut r)?;
    shell.script = Wire::get(&mut r)?;
    shell.line = u32::get(&mut r)?;
    shell.errexit_suppressed = u32::get(&mut r)?;
    let ignored: Vec<i32> = Wire::get(&mut r)?;
    shell.traps.install_ignored(&ignored);
    let open_fds: Vec<i32> = Wire::get(&mut r)?;
    shell.fds.user.clear();
    for fd in open_fds {
        if os::is_open(fd) {
            shell.fds.user.insert(fd);
        }
    }
    let program = Program::get(&mut r)?;
    if !r.is_empty() {
        return None;
    }
    Some((shell, program))
}

fn check_errexit(shell: &Shell, status: i32) -> Exec<i32> {
    if status != 0 && shell.option(Opt::Errexit) && shell.errexit_suppressed == 0 {
        Err(Flow::Exit(status))
    } else {
        Ok(status)
    }
}

fn can_access(meta: &fs::Metadata, mask: u32, is_exec: bool) -> bool {
    let uid = process::getuid();
    let mode = meta.mode();
    if uid == 0 {
        return if is_exec {
            meta.is_dir() || (mode & 0o111 != 0)
        } else {
            true
        };
    }
    let gid = process::getgid();
    if meta.uid() == uid {
        ((mode >> 6) & mask) != 0
    } else if meta.gid() == gid {
        ((mode >> 3) & mask) != 0
    } else {
        (mode & mask) != 0
    }
}

fn open_noclobber(path: &str) -> Result<File, String> {
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o666)
        .open(path)
    {
        Ok(f) => Ok(f),
        Err(Errno::EEXIST) => match fs::metadata(path) {
            Ok(meta) if !meta.is_file() => OpenOptions::new()
                .write(true)
                .open(path)
                .map_err(|e| format!("{path}: {e}")),
            _ => Err(format!("{path}: cannot overwrite existing file")),
        },
        Err(e) => Err(format!("{path}: {e}")),
    }
}

impl Shell {
    /// Execute a parsed program and return its exit status.
    pub fn run_program(&mut self, program: &Program) -> Exec<i32> {
        let mut last = 0;
        for item in &program.items {
            self.run_pending_traps()?;
            if item.background {
                last = self.exec_background(&item.list)?;
            } else {
                last = self.exec_and_or(&item.list)?;
            }
            self.status = last;
        }
        if program.items.is_empty() {
            self.status = 0;
        }
        Ok(last)
    }

    /// Parse and execute shell source text, optionally attributing diagnostics
    /// to `name`.
    pub fn run_source(&mut self, source: &str, name: Option<&str>) -> Exec<i32> {
        let saved_script = self.script.clone();
        let saved_line = self.line;
        if let Some(script_name) = name {
            self.script = Some(script_name.into());
        }
        self.line = 1;

        let mut parser = Parser::new(source, true);
        let mut last = 0;
        let result = loop {
            match parser.next_command(&self.aliases) {
                Ok(Some(program)) => {
                    if !self.option(Opt::Noexec) {
                        match self.run_program(&program) {
                            Ok(code) => {
                                last = code;
                                self.status = code;
                            }
                            Err(flow) => break Err(flow),
                        }
                    }
                }
                Ok(None) => {
                    self.status = last;
                    break Ok(last);
                }
                Err(err) => {
                    self.line = err.line;
                    self.error(&err.message);
                    self.status = 2;
                    break Err(Flow::Abort(2));
                }
            }
        };

        self.script = saved_script;
        self.line = saved_line;
        result
    }

    /// Read and execute a shell script file.
    pub fn run_file(&mut self, path_str: &str) -> Exec<i32> {
        let bytes = match fs::read(path_str) {
            Ok(b) => b,
            Err(Errno::ENOENT) => {
                self.error(&format!(
                    "{path_str}: cannot open: No such file or directory"
                ));
                self.status = 127;
                return Err(Flow::Abort(127));
            }
            Err(e) => {
                self.error(&format!("{path_str}: cannot open: {e}"));
                self.status = 126;
                return Err(Flow::Abort(126));
            }
        };
        if bytes.contains(&0) {
            self.error(&format!("{path_str}: cannot execute binary file"));
            self.status = 126;
            return Err(Flow::Abort(126));
        }
        let text = String::from_utf8_lossy(&bytes).into_owned();
        self.run_source(&text, Some(path_str))
    }

    /// Execute `program` in a subshell and capture its standard output with
    /// trailing newlines stripped.
    pub fn command_substitution(&mut self, program: &Program) -> Exec<String> {
        let (mut reader, writer) = match io::pipe() {
            Ok(p) => p,
            Err(e) => return Err(self.fatal(&format!("pipe: {e}"), 1)),
        };

        let mut child = self.spawn_subshell_program(
            program,
            None,
            Some(Stdio::from(writer)),
            None,
            None,
            false,
        )?;

        let mut bytes = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => bytes.extend_from_slice(&buf[..n]),
                Err(Errno::EINTR) => {
                    self.run_pending_traps()?;
                }
                Err(e) => {
                    let _ = child.wait();
                    return Err(self.fatal(&format!("command substitution read: {e}"), 1));
                }
            }
        }
        drop(reader);

        let pid = child.id() as i32;
        let code = loop {
            match process::waitpid(pid, 0) {
                Ok(Some((_, status))) => break status.shell_code(),
                Ok(None) => continue,
                Err(Errno::EINTR) => {
                    self.run_pending_traps()?;
                }
                Err(Errno::ECHILD) => break 0,
                Err(e) => return Err(self.fatal(&format!("waitpid: {e}"), 1)),
            }
        };
        self.substitution_status = Some(code);

        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        while text.ends_with('\n') {
            text.pop();
        }
        Ok(text)
    }

    /// Search `PATH` for an executable command named `name`.
    pub fn find_in_path(&self, name: &str) -> Option<String> {
        match self.resolve_external(name) {
            ResolvedExternal::Path(p) => Some(p),
            ResolvedExternal::NotFound | ResolvedExternal::NotExecutable(_) => None,
        }
    }

    /// Implement the `exec` builtin (replace the shell image or keep
    /// redirections).
    ///
    /// Because Ferrite has `spawn` and no `execve`, invoking a command through
    /// `exec` spawns it with the shell's current descriptors and environment,
    /// waits for it, clears the `EXIT` trap, and exits with the child's status.
    pub fn exec_replace(&mut self, args: &[String]) -> Exec<i32> {
        let args = if args.first().map(String::as_str) == Some("--") {
            &args[1..]
        } else {
            args
        };
        if args.is_empty() {
            return Ok(0);
        }
        let name = &args[0];
        let code = self.run_external_with_env(name, &args[1..], &[], false)?;
        let _ = self.traps.clear(TRAP_EXIT);
        Err(Flow::Exit(code))
    }

    /// Invoke an external program directly, bypassing shell functions and
    /// builtins.
    pub fn call_external(&mut self, name: &str, args: &[String]) -> Exec<i32> {
        let code = self.run_external_with_env(name, args, &[], true)?;
        self.status = code;
        check_errexit(self, code)
    }

    fn resolve_external(&self, name: &str) -> ResolvedExternal {
        if name.is_empty() {
            return ResolvedExternal::NotFound;
        }
        if name.contains('/') {
            return match fs::metadata(name) {
                Ok(m) if m.is_dir() => ResolvedExternal::NotExecutable("is a directory".into()),
                Ok(m) if m.is_file() && can_access(&m, 1, true) => {
                    ResolvedExternal::Path(name.into())
                }
                Ok(_) => ResolvedExternal::NotExecutable("permission denied".into()),
                Err(Errno::ENOENT) | Err(Errno::ENOTDIR) => ResolvedExternal::NotFound,
                Err(e) => ResolvedExternal::NotExecutable(format!("{e}")),
            };
        }

        let path_val = match self.vars.get("PATH") {
            Some(v) => v.scalar().unwrap_or(""),
            None => "/bin",
        };
        if path_val.is_empty() {
            return ResolvedExternal::NotFound;
        }
        let mut denied = None;
        for dir in path_val.split(':') {
            let dir = if dir.is_empty() { "." } else { dir };
            let candidate = path::join(dir, name);
            match fs::metadata(&candidate) {
                Ok(m) if m.is_file() && can_access(&m, 1, true) => {
                    return ResolvedExternal::Path(candidate);
                }
                Ok(m) if m.is_file() && denied.is_none() => {
                    denied = Some("permission denied".into());
                }
                _ => {}
            }
        }
        match denied {
            Some(reason) => ResolvedExternal::NotExecutable(reason),
            None => ResolvedExternal::NotFound,
        }
    }

    fn spawn_subshell_program(
        &mut self,
        program: &Program,
        stdin: Option<Stdio>,
        stdout: Option<Stdio>,
        stderr: Option<Stdio>,
        pgid: Option<i32>,
        foreground: bool,
    ) -> Exec<Child> {
        let payload = serialize_subshell(self, program);
        let state_file = match os::data_file(&payload) {
            Ok(f) => f,
            Err(e) => return Err(self.fatal(&format!("subshell state: {e}"), 1)),
        };
        let state_fd = self
            .fds
            .user
            .iter()
            .next_back()
            .copied()
            .unwrap_or(9)
            .max(59)
            + 1;

        let _ = io::stdout().flush();
        let mut cmd = ProcCommand::new(&self.self_path);
        cmd.arg(SUBSHELL_FLAG);
        cmd.arg(state_fd.to_string());
        cmd.env_clear();
        cmd.envs(self.vars.environment());
        if let Some(s) = stdin {
            cmd.stdin(s);
        }
        if let Some(s) = stdout {
            cmd.stdout(s);
        }
        if let Some(s) = stderr {
            cmd.stderr(s);
        }
        for &fd in &self.fds.user {
            if fd >= 3 && fd != state_fd && os::is_open(fd) {
                cmd.fd(fd, &fd);
            }
        }
        cmd.fd(state_fd, &state_file);
        if let Some(pg) = pgid {
            cmd.process_group(pg);
        }
        if foreground {
            cmd.foreground(true);
        }
        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return Err(self.fatal(&format!("subshell spawn: {e}"), 1)),
        };
        drop(state_file);
        Ok(child)
    }

    fn exec_background(&mut self, list: &AndOr) -> Exec<i32> {
        let prog = Program {
            items: vec![Item {
                list: list.clone(),
                background: false,
            }],
        };
        let stdin = if self.option(Opt::Monitor) {
            None
        } else {
            Some(Stdio::null())
        };
        let child = self.spawn_subshell_program(&prog, stdin, None, None, Some(0), false)?;
        let pid = child.id() as i32;
        let pgid = pid;
        self.last_background = Some(pid);
        let job_id = self.jobs.add(
            pgid,
            vec![pid],
            list.text.clone(),
            crate::jobs::JobState::Running,
        );
        if self.interactive() {
            os::warn(&format!("[{job_id}] {pid}"));
        }
        self.status = 0;
        Ok(0)
    }

    fn exec_and_or(&mut self, list: &AndOr) -> Exec<i32> {
        if list.rest.is_empty() {
            return self.exec_pipeline(&list.first);
        }

        self.errexit_suppressed += 1;
        let first_res = self.exec_pipeline(&list.first);
        self.errexit_suppressed -= 1;
        let mut status = first_res?;
        self.status = status;

        for (idx, (is_and, pipeline)) in list.rest.iter().enumerate() {
            let run_next = if *is_and { status == 0 } else { status != 0 };
            if !run_next {
                continue;
            }
            let is_last = idx + 1 == list.rest.len();
            if !is_last {
                self.errexit_suppressed += 1;
                let res = self.exec_pipeline(pipeline);
                self.errexit_suppressed -= 1;
                status = res?;
            } else {
                status = self.exec_pipeline(pipeline)?;
            }
            self.status = status;
        }
        Ok(status)
    }

    fn exec_pipeline(&mut self, pipeline: &Pipeline) -> Exec<i32> {
        let start = pipeline.timed.then(Instant::now);
        let cpu_start = pipeline.timed.then(time::process_cpu_time);

        if pipeline.commands.is_empty() {
            let code = if pipeline.negate { 1 } else { 0 };
            self.status = code;
            self.pipe_status = vec![code];
            if let (Some(s), Some(cs)) = (start, cpu_start) {
                print_timing(s, cs);
            }
            return Ok(code);
        }

        if pipeline.negate {
            self.errexit_suppressed += 1;
        }

        let res = if pipeline.commands.len() == 1 {
            let r = self.exec_command(&pipeline.commands[0]);
            r.map(|c| vec![c])
        } else {
            self.exec_multi_pipeline(pipeline)
        };

        if pipeline.negate {
            self.errexit_suppressed -= 1;
        }

        if let (Some(s), Some(cs)) = (start, cpu_start) {
            print_timing(s, cs);
        }

        let statuses = res?;
        self.pipe_status = statuses.clone();
        let raw_code = if self.option(Opt::Pipefail) {
            statuses
                .iter()
                .rev()
                .copied()
                .find(|&c| c != 0)
                .unwrap_or(0)
        } else {
            statuses.last().copied().unwrap_or(0)
        };
        let final_code = if pipeline.negate {
            i32::from(raw_code == 0)
        } else {
            raw_code
        };
        self.status = final_code;
        if pipeline.negate {
            Ok(final_code)
        } else {
            check_errexit(self, final_code)
        }
    }

    fn exec_multi_pipeline(&mut self, pipeline: &Pipeline) -> Exec<Vec<i32>> {
        let n = pipeline.commands.len();
        let mut pipes = Vec::with_capacity(n - 1);
        for _ in 0..(n - 1) {
            match io::pipe() {
                Ok(p) => pipes.push((Some(p.0), Some(p.1))),
                Err(e) => return Err(self.fatal(&format!("pipe: {e}"), 1)),
            }
        }

        let monitor = self.option(Opt::Monitor) && self.terminal.is_some();
        let mut pgid: i32 = 0;
        let mut pids = Vec::with_capacity(n);

        for (i, command) in pipeline.commands.iter().enumerate() {
            let stdin = if i == 0 {
                None
            } else {
                pipes[i - 1].0.take().map(Stdio::from)
            };
            let stdout = if i + 1 == n {
                None
            } else {
                pipes[i].1.take().map(Stdio::from)
            };
            let stage_pgid = if monitor {
                Some(if i == 0 { 0 } else { pgid })
            } else {
                None
            };
            let foreground = monitor && i == 0;

            let spawn_res = match self
                .try_spawn_fast_external_stage(command, stdin, stdout, stage_pgid, foreground)
            {
                Ok(Ok(child)) => Ok(child),
                Ok(Err((stdin_back, stdout_back))) => {
                    let stage_prog = Program::single(command.clone());
                    self.spawn_subshell_program(
                        &stage_prog,
                        stdin_back,
                        stdout_back,
                        None,
                        stage_pgid,
                        foreground,
                    )
                }
                Err(flow) => Err(flow),
            };

            let child = match spawn_res {
                Ok(child) => child,
                Err(flow) => {
                    drop(pipes);
                    self.cleanup_partial_pipeline(pgid, &pids, monitor);
                    return Err(flow);
                }
            };

            let pid = child.id() as i32;
            if monitor && i == 0 {
                pgid = pid;
            }
            pids.push(pid);
        }

        // All pipe ends were taken and moved into spawned children; drop vector.
        drop(pipes);

        self.wait_foreground_pipeline(pgid, &pids, &pipeline.text)
    }

    /// Terminate and reap any already-spawned pipeline stages after a later
    /// stage fails to spawn, and restore terminal ownership if taken.
    fn cleanup_partial_pipeline(&mut self, pgid: i32, pids: &[i32], monitor: bool) {
        if !pids.is_empty() {
            if monitor && pgid > 0 {
                let _ = process::kill(-pgid, SIGKILL);
            }
            for &pid in pids {
                let _ = process::kill(pid, SIGKILL);
            }
            for &pid in pids {
                loop {
                    match process::waitpid(pid, 0) {
                        Ok(Some(_)) | Err(Errno::ECHILD) => break,
                        Ok(None) | Err(Errno::EINTR) => continue,
                        Err(_) => break,
                    }
                }
            }
        }
        if monitor {
            self.reclaim_terminal();
        }
    }

    /// Fast-path spawning for a pipeline stage that is a simple external
    /// command without redirections, prefix assignments, builtins, or functions.
    fn try_spawn_fast_external_stage(
        &mut self,
        command: &Command,
        stdin: Option<Stdio>,
        stdout: Option<Stdio>,
        pgid: Option<i32>,
        foreground: bool,
    ) -> Exec<FastStageSpawn> {
        if self.option(Opt::Xtrace) {
            return Ok(Err((stdin, stdout)));
        }
        let Command::Simple(simple) = command else {
            return Ok(Err((stdin, stdout)));
        };
        if !simple.assigns.is_empty() || !simple.redirects.is_empty() || simple.args.is_empty() {
            return Ok(Err((stdin, stdout)));
        }
        // Only fast-path when all args are static literals (avoiding side
        // effects from expansions leaking out of the pipeline subshell).
        let mut words = Vec::with_capacity(simple.args.len());
        for arg in &simple.args {
            match arg {
                Arg::Word(w) => match w.as_literal() {
                    Some(lit) if !lit.starts_with('~') && !lit.contains(['*', '?', '[', '{']) => {
                        words.push(lit.to_string());
                    }
                    _ => return Ok(Err((stdin, stdout))),
                },
                Arg::Assign(_) => return Ok(Err((stdin, stdout))),
            }
        }
        let Some(name) = words.first() else {
            return Ok(Err((stdin, stdout)));
        };
        if builtins::is_builtin(name) || self.functions.contains_key(name) {
            return Ok(Err((stdin, stdout)));
        }
        let ResolvedExternal::Path(exec_path) = self.resolve_external(name) else {
            // Fall back to subshell so 126/127 error messages and exit status
            // are reported identically to standalone execution.
            return Ok(Err((stdin, stdout)));
        };

        let _ = io::stdout().flush();
        let mut cmd = ProcCommand::new(&exec_path);
        cmd.arg0(name);
        cmd.args(&words[1..]);
        cmd.env_clear();
        cmd.envs(self.vars.environment());
        if let Some(s) = stdin {
            cmd.stdin(s);
        }
        if let Some(s) = stdout {
            cmd.stdout(s);
        }
        for &fd in &self.fds.user {
            if fd >= 3 && os::is_open(fd) {
                cmd.fd(fd, &fd);
            }
        }
        if let Some(pg) = pgid {
            cmd.process_group(pg);
        }
        if foreground {
            cmd.foreground(true);
        }
        match cmd.spawn() {
            Ok(child) => Ok(Ok(child)),
            Err(e) => Err(self.fatal(&format!("{name}: {e}"), 126)),
        }
    }

    fn exec_command(&mut self, command: &Command) -> Exec<i32> {
        match command {
            Command::Simple(simple) => self.exec_simple(simple),
            Command::Compound {
                line,
                body,
                redirects,
            } => {
                self.line = *line;
                self.exec_compound(body, redirects)
            }
            Command::Function(func) => {
                self.functions.insert(func.name.clone(), Rc::clone(func));
                self.status = 0;
                Ok(0)
            }
        }
    }

    fn exec_simple(&mut self, simple: &Simple) -> Exec<i32> {
        self.line = simple.line;
        self.substitution_status = None;

        // Expand command words first, detecting declaration builtins so their
        // `Arg::Assign` arguments remain structured for Track 6.
        let mut words: Vec<String> = Vec::new();
        let mut decl_args: Option<Vec<Arg>> = None;

        for (i, arg) in simple.args.iter().enumerate() {
            match arg {
                Arg::Word(word) => {
                    self.expand_word_into(word, &mut words)?;
                    if !words.is_empty() && builtins::is_declaration(&words[0]) {
                        let mut rest = Vec::new();
                        for extra in &words[1..] {
                            rest.push(Arg::Word(quoted_word(extra.clone())));
                        }
                        words.truncate(1);
                        rest.extend_from_slice(&simple.args[i + 1..]);
                        decl_args = Some(rest);
                        break;
                    }
                }
                Arg::Assign(assign) => {
                    let expanded = self.assign_to_word(assign)?;
                    words.push(expanded);
                }
            }
        }

        // Case 1: Only assignments and/or redirections, no command word.
        if words.is_empty() {
            if self.option(Opt::Xtrace) && !simple.assigns.is_empty() {
                self.trace_simple(&simple.assigns, &[], &[]);
            }
            for assign in &simple.assigns {
                self.apply_permanent_assign(assign)?;
            }
            if !simple.redirects.is_empty() {
                let mut saved = SavedFds::default();
                let res = self.apply_redirects(&simple.redirects, Some(&mut saved));
                saved.restore(self);
                if let Err(code) = res? {
                    self.status = code;
                    return check_errexit(self, code);
                }
            }
            let code = self.substitution_status.unwrap_or(0);
            self.status = code;
            return check_errexit(self, code);
        }

        let name = words[0].clone();
        let cmd_args = &words[1..];

        if self.option(Opt::Xtrace) {
            let mut decl_trace_parts = Vec::new();
            if let Some(raw_decl) = decl_args.take() {
                let (expanded_decl, trace_parts) = self.expand_decl_args_for_trace(&raw_decl)?;
                decl_args = Some(expanded_decl);
                decl_trace_parts = trace_parts;
            }
            self.trace_simple(&simple.assigns, &words, &decl_trace_parts);
        }

        // POSIX command search order:
        // 1. Special builtin
        if builtins::is_special(&name) {
            let is_exec = name == "exec";
            let exec_has_cmd = is_exec && exec_has_command_operand(cmd_args);
            for assign in &simple.assigns {
                self.apply_permanent_assign(assign)?;
                if exec_has_cmd {
                    self.vars.set_exported(&assign.name, true);
                }
            }
            let mut saved = SavedFds::default();
            let redir_res = if is_exec {
                self.apply_redirects(&simple.redirects, None)
            } else {
                self.apply_redirects(&simple.redirects, Some(&mut saved))
            };
            match redir_res {
                Ok(Ok(())) => {}
                Ok(Err(code)) => {
                    if !is_exec {
                        saved.restore(self);
                    }
                    self.status = code;
                    return Err(Flow::Abort(code));
                }
                Err(flow) => {
                    if !is_exec {
                        saved.restore(self);
                    }
                    return Err(flow);
                }
            }
            let res = if name == "exit"
                && (cmd_args.is_empty() || cmd_args == ["--"])
                && let Some(code) = self.traps.active_exit_status()
            {
                Err(Flow::Exit(code))
            } else if let Some(d_args) = &decl_args {
                builtins::dispatch_declaration(self, &name, d_args).unwrap_or(Ok(0))
            } else {
                builtins::dispatch(self, &name, cmd_args).unwrap_or(Ok(0))
            };
            if !is_exec {
                saved.restore(self);
            }
            let code = res?;
            self.status = code;
            return check_errexit(self, code);
        }

        // 2. Shell function
        if let Some(func) = self.functions.get(&name).cloned() {
            let temp_assigns = self.eval_temp_assigns(&simple.assigns)?;
            let mut saved = SavedFds::default();
            match self.apply_redirects(&simple.redirects, Some(&mut saved)) {
                Ok(Ok(())) => {}
                Ok(Err(code)) => {
                    saved.restore(self);
                    self.status = code;
                    return check_errexit(self, code);
                }
                Err(flow) => {
                    saved.restore(self);
                    return Err(flow);
                }
            }
            let res = self.call_function(&func, cmd_args, &temp_assigns);
            saved.restore(self);
            let code = res?;
            self.status = code;
            return check_errexit(self, code);
        }

        // 3. Regular builtin
        if builtins::is_builtin(&name) {
            let temp_assigns = self.eval_temp_assigns(&simple.assigns)?;
            let mut saved = SavedFds::default();
            match self.apply_redirects(&simple.redirects, Some(&mut saved)) {
                Ok(Ok(())) => {}
                Ok(Err(code)) => {
                    saved.restore(self);
                    self.status = code;
                    return check_errexit(self, code);
                }
                Err(flow) => {
                    saved.restore(self);
                    return Err(flow);
                }
            }
            let temp_guard = match SavedTempVars::install(self, &temp_assigns) {
                Ok(guard) => guard,
                Err(flow) => {
                    saved.restore(self);
                    return Err(flow);
                }
            };
            let res = if let Some(d_args) = &decl_args {
                builtins::dispatch_declaration(self, &name, d_args).unwrap_or(Ok(0))
            } else {
                builtins::dispatch(self, &name, cmd_args).unwrap_or(Ok(0))
            };
            temp_guard.restore(self);
            saved.restore(self);
            let code = res?;
            self.status = code;
            return check_errexit(self, code);
        }

        // 4. External program
        let temp_env = self.eval_temp_assigns(&simple.assigns)?;
        let mut saved = SavedFds::default();
        match self.apply_redirects(&simple.redirects, Some(&mut saved)) {
            Ok(Ok(())) => {}
            Ok(Err(code)) => {
                saved.restore(self);
                self.status = code;
                return check_errexit(self, code);
            }
            Err(flow) => {
                saved.restore(self);
                return Err(flow);
            }
        }
        let res = self.run_external_with_env(&name, cmd_args, &temp_env, true);
        saved.restore(self);
        let code = res?;
        self.status = code;
        check_errexit(self, code)
    }

    fn run_external_with_env(
        &mut self,
        name: &str,
        args: &[String],
        extra_env: &[(String, String)],
        use_job_control: bool,
    ) -> Exec<i32> {
        let exec_path = match self.resolve_external(name) {
            ResolvedExternal::Path(p) => p,
            ResolvedExternal::NotFound => {
                self.error(&format!("{name}: not found"));
                return Ok(127);
            }
            ResolvedExternal::NotExecutable(reason) => {
                self.error(&format!("{name}: {reason}"));
                return Ok(126);
            }
        };

        let _ = io::stdout().flush();
        let mut cmd = ProcCommand::new(&exec_path);
        cmd.arg0(name);
        cmd.args(args);
        cmd.env_clear();
        cmd.envs(self.vars.environment());
        cmd.envs(extra_env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        for &fd in &self.fds.user {
            if fd >= 3 && os::is_open(fd) {
                cmd.fd(fd, &fd);
            }
        }
        let monitor = use_job_control && self.option(Opt::Monitor) && self.terminal.is_some();
        if monitor {
            cmd.process_group(0).foreground(true);
        }

        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(Errno::ENOENT) => {
                self.error(&format!("{name}: not found"));
                return Ok(127);
            }
            Err(e) => {
                self.error(&format!("{name}: {e}"));
                return Ok(126);
            }
        };

        let pid = child.id() as i32;
        let pgid = if monitor { pid } else { 0 };
        let cmd_text = if args.is_empty() {
            name.into()
        } else {
            format!("{name} {}", args.join(" "))
        };
        let codes = self.wait_foreground_pipeline(pgid, &[pid], &cmd_text)?;
        Ok(codes.first().copied().unwrap_or(0))
    }

    fn call_function(
        &mut self,
        func: &Function,
        args: &[String],
        temp_assigns: &[(String, String)],
    ) -> Exec<i32> {
        if self.function_depth >= MAX_CALL_DEPTH {
            return Err(self.fatal(
                &format!("{}: maximum function nesting level exceeded", func.name),
                1,
            ));
        }

        let has_temp = !temp_assigns.is_empty();
        if has_temp {
            self.vars.push_scope();
            if let Err(flow) = self.install_temp_assigns(temp_assigns) {
                self.vars.pop_scope();
                return Err(flow);
            }
        }

        let saved_params = core::mem::replace(&mut self.params, args.to_vec());
        self.vars.push_scope();
        self.function_depth += 1;

        let res = self.exec_command(&func.body);

        self.function_depth -= 1;
        self.vars.pop_scope();
        self.params = saved_params;
        if has_temp {
            self.vars.pop_scope();
        }

        match res {
            Ok(code) | Err(Flow::Return(code)) => Ok(code),
            Err(other) => Err(other),
        }
    }

    fn apply_permanent_assign(&mut self, assign: &Assign) -> Exec<()> {
        match &assign.value {
            AssignValue::Scalar(word) => {
                let value = self.expand_assignment(word)?;
                if let Some(idx_word) = &assign.index {
                    let idx = self.arithmetic(idx_word)?;
                    let res = if assign.append {
                        let mut cur = self
                            .vars
                            .element(&assign.name, idx)
                            .unwrap_or("")
                            .to_string();
                        cur.push_str(&value);
                        self.vars.set_element(&assign.name, idx, cur)
                    } else {
                        self.vars.set_element(&assign.name, idx, value)
                    };
                    self.after_set(&assign.name, res)
                } else {
                    let res = if assign.append {
                        self.vars.append(&assign.name, &value)
                    } else {
                        self.vars.set(&assign.name, value)
                    };
                    self.after_set(&assign.name, res)
                }
            }
            AssignValue::Array(elements) => {
                let array = self.expand_array(elements, &assign.name, assign.append)?;
                let res = self.vars.set_array(&assign.name, array);
                self.after_set(&assign.name, res)
            }
        }
    }

    fn eval_temp_assigns(&mut self, assigns: &[Assign]) -> Exec<Vec<(String, String)>> {
        let mut out = Vec::with_capacity(assigns.len());
        for assign in assigns {
            match &assign.value {
                AssignValue::Scalar(word) => {
                    let val = self.expand_assignment(word)?;
                    let final_val = if assign.append {
                        let mut prev = self.vars.value(&assign.name).unwrap_or("").to_string();
                        prev.push_str(&val);
                        prev
                    } else {
                        val
                    };
                    out.push((assign.name.clone(), final_val));
                }
                AssignValue::Array(elements) => {
                    let arr = self.expand_array(elements, &assign.name, assign.append)?;
                    let val = arr.get(&0).cloned().unwrap_or_default();
                    out.push((assign.name.clone(), val));
                }
            }
        }
        Ok(out)
    }

    fn install_temp_assigns(&mut self, assigns: &[(String, String)]) -> Exec<()> {
        for (name, val) in assigns {
            if let Err(msg) = self.vars.make_local(name) {
                return Err(self.fatal(&msg, 1));
            }
            if let Err(msg) = self.vars.set(name, val.clone()) {
                return Err(self.fatal(&msg, 1));
            }
            self.vars.set_exported(name, true);
        }
        Ok(())
    }

    fn assign_to_word(&mut self, assign: &Assign) -> Exec<String> {
        let op = if assign.append { "+=" } else { "=" };
        match &assign.value {
            AssignValue::Scalar(word) => {
                let val = self.expand_assignment(word)?;
                if let Some(idx) = &assign.index {
                    let i = self.expand_string(idx)?;
                    Ok(format!("{}[{i}]{op}{val}", assign.name))
                } else {
                    Ok(format!("{}{op}{val}", assign.name))
                }
            }
            AssignValue::Array(elems) => {
                let arr = self.expand_array(elems, &assign.name, false)?;
                let joined: Vec<String> = arr.values().cloned().collect();
                Ok(format!("{}{op}({})", assign.name, joined.join(" ")))
            }
        }
    }

    /// Expand declaration builtin arguments once for `set -x` tracing and
    /// return pre-expanded `Arg` values protected from re-expansion.
    fn expand_decl_args_for_trace(&mut self, args: &[Arg]) -> Exec<(Vec<Arg>, Vec<String>)> {
        let mut expanded_args = Vec::with_capacity(args.len());
        let mut trace_parts = Vec::with_capacity(args.len());
        for arg in args {
            match arg {
                Arg::Word(word) => {
                    let mut words = Vec::new();
                    self.expand_word_into(word, &mut words)?;
                    for w in words {
                        trace_parts.push(quote(&w));
                        expanded_args.push(Arg::Word(quoted_word(w)));
                    }
                }
                Arg::Assign(assign) => {
                    let op = if assign.append { "+=" } else { "=" };
                    let (pre_index, idx_trace) = match &assign.index {
                        Some(idx_word) => {
                            let idx = self.arithmetic(idx_word)?;
                            let s = idx.to_string();
                            (Some(quoted_word(s.clone())), Some(s))
                        }
                        None => (None, None),
                    };
                    let (pre_value, val_trace) = match &assign.value {
                        AssignValue::Scalar(word) => {
                            let val = self.expand_assignment(word)?;
                            let traced = quote(&val);
                            (AssignValue::Scalar(quoted_word(val)), traced)
                        }
                        AssignValue::Array(elements) => {
                            let mut pre_elems = Vec::with_capacity(elements.len());
                            let mut elem_traces = Vec::with_capacity(elements.len());
                            for (key_opt, word) in elements {
                                match key_opt {
                                    Some(key) => {
                                        let idx = self.arithmetic(key)?;
                                        let val = self.expand_assignment(word)?;
                                        elem_traces.push(format!("[{idx}]={}", quote(&val)));
                                        pre_elems.push((
                                            Some(quoted_word(idx.to_string())),
                                            quoted_word(val),
                                        ));
                                    }
                                    None => {
                                        let mut vals = Vec::new();
                                        self.expand_word_into(word, &mut vals)?;
                                        for val in vals {
                                            elem_traces.push(quote(&val));
                                            pre_elems.push((None, quoted_word(val)));
                                        }
                                    }
                                }
                            }
                            (
                                AssignValue::Array(pre_elems),
                                format!("({})", elem_traces.join(" ")),
                            )
                        }
                    };
                    let formatted = match idx_trace {
                        Some(idx) => format!("{}[{idx}]{op}{val_trace}", assign.name),
                        None => format!("{}{op}{val_trace}", assign.name),
                    };
                    trace_parts.push(formatted);
                    expanded_args.push(Arg::Assign(Assign {
                        name: assign.name.clone(),
                        index: pre_index,
                        append: assign.append,
                        value: pre_value,
                    }));
                }
            }
        }
        Ok((expanded_args, trace_parts))
    }

    fn trace_simple(&mut self, assigns: &[Assign], words: &[String], extra_parts: &[String]) {
        let prev = self.option(Opt::Xtrace);
        self.opts.set(Opt::Xtrace, false);
        let ps4_raw = self.vars.value("PS4").unwrap_or("+ ").to_string();
        let ps4 = match Parser::new(&ps4_raw, true).expanding_text() {
            Ok(w) => self.expand_string(&w).unwrap_or(ps4_raw),
            Err(_) => ps4_raw,
        };
        self.opts.set(Opt::Xtrace, prev);

        let mut parts = Vec::new();
        for a in assigns {
            if let AssignValue::Scalar(w) = &a.value
                && let Some(text) = w.static_text()
            {
                parts.push(format!("{}={}", a.name, quote(&text)));
            } else {
                parts.push(format!("{}=...", a.name));
            }
        }
        for w in words {
            parts.push(quote(w));
        }
        for extra in extra_parts {
            parts.push(extra.clone());
        }
        let line = format!("{ps4}{}\n", parts.join(" "));
        let _ = os::write_all(2, line.as_bytes());
    }

    fn apply_redirects(
        &mut self,
        redirects: &[Redirect],
        mut saved: Option<&mut SavedFds>,
    ) -> Exec<Result<(), i32>> {
        let _ = io::stdout().flush();
        for redir in redirects {
            let default_fd = match redir.kind {
                RedirKind::Read
                | RedirKind::ReadWrite
                | RedirKind::DupIn
                | RedirKind::HereDoc
                | RedirKind::HereString => 0,
                RedirKind::Write
                | RedirKind::Clobber
                | RedirKind::Append
                | RedirKind::DupOut
                | RedirKind::Both
                | RedirKind::BothAppend => 1,
            };
            let target_fd = redir.fd.unwrap_or(default_fd);
            if target_fd < 0 {
                self.error("bad file descriptor");
                return Ok(Err(1));
            }

            if !matches!(redir.kind, RedirKind::DupIn | RedirKind::DupOut)
                && let Some(s) = saved.as_deref_mut()
            {
                if let Err(e) = s.save_once(self, target_fd) {
                    self.error(&format!("redirect: {e}"));
                    return Ok(Err(1));
                }
                if matches!(redir.kind, RedirKind::Both | RedirKind::BothAppend)
                    && let Err(e) = s.save_once(self, 2)
                {
                    self.error(&format!("redirect: {e}"));
                    return Ok(Err(1));
                }
            }

            match redir.kind {
                RedirKind::Read => {
                    let path_str = self.expand_string(&redir.target)?;
                    let file = match File::open(&path_str) {
                        Ok(f) => f,
                        Err(e) => {
                            self.error(&format!("{path_str}: {e}"));
                            return Ok(Err(1));
                        }
                    };
                    if let Err(c) = self.install_owned_fd(file, target_fd) {
                        return Ok(Err(c));
                    }
                }
                RedirKind::Write => {
                    let path_str = self.expand_string(&redir.target)?;
                    let file = if self.option(Opt::Noclobber) {
                        match open_noclobber(&path_str) {
                            Ok(f) => f,
                            Err(msg) => {
                                self.error(&msg);
                                return Ok(Err(1));
                            }
                        }
                    } else {
                        match OpenOptions::new()
                            .write(true)
                            .create(true)
                            .truncate(true)
                            .mode(0o666)
                            .open(&path_str)
                        {
                            Ok(f) => f,
                            Err(e) => {
                                self.error(&format!("{path_str}: {e}"));
                                return Ok(Err(1));
                            }
                        }
                    };
                    if let Err(c) = self.install_owned_fd(file, target_fd) {
                        return Ok(Err(c));
                    }
                }
                RedirKind::Clobber => {
                    let path_str = self.expand_string(&redir.target)?;
                    let file = match OpenOptions::new()
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .mode(0o666)
                        .open(&path_str)
                    {
                        Ok(f) => f,
                        Err(e) => {
                            self.error(&format!("{path_str}: {e}"));
                            return Ok(Err(1));
                        }
                    };
                    if let Err(c) = self.install_owned_fd(file, target_fd) {
                        return Ok(Err(c));
                    }
                }
                RedirKind::Append => {
                    let path_str = self.expand_string(&redir.target)?;
                    let file = match OpenOptions::new()
                        .write(true)
                        .create(true)
                        .append(true)
                        .mode(0o666)
                        .open(&path_str)
                    {
                        Ok(f) => f,
                        Err(e) => {
                            self.error(&format!("{path_str}: {e}"));
                            return Ok(Err(1));
                        }
                    };
                    if let Err(c) = self.install_owned_fd(file, target_fd) {
                        return Ok(Err(c));
                    }
                }
                RedirKind::ReadWrite => {
                    let path_str = self.expand_string(&redir.target)?;
                    let file = match OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create(true)
                        .mode(0o666)
                        .open(&path_str)
                    {
                        Ok(f) => f,
                        Err(e) => {
                            self.error(&format!("{path_str}: {e}"));
                            return Ok(Err(1));
                        }
                    };
                    if let Err(c) = self.install_owned_fd(file, target_fd) {
                        return Ok(Err(c));
                    }
                }
                RedirKind::Both => {
                    let path_str = self.expand_string(&redir.target)?;
                    let file = if self.option(Opt::Noclobber) {
                        match open_noclobber(&path_str) {
                            Ok(f) => f,
                            Err(msg) => {
                                self.error(&msg);
                                return Ok(Err(1));
                            }
                        }
                    } else {
                        match OpenOptions::new()
                            .write(true)
                            .create(true)
                            .truncate(true)
                            .mode(0o666)
                            .open(&path_str)
                        {
                            Ok(f) => f,
                            Err(e) => {
                                self.error(&format!("{path_str}: {e}"));
                                return Ok(Err(1));
                            }
                        }
                    };
                    if let Err(c) = self.install_owned_fd(file, target_fd) {
                        return Ok(Err(c));
                    }
                    if let Err(c) = self.install_fd(target_fd, 2) {
                        return Ok(Err(c));
                    }
                }
                RedirKind::BothAppend => {
                    let path_str = self.expand_string(&redir.target)?;
                    let file = match OpenOptions::new()
                        .write(true)
                        .create(true)
                        .append(true)
                        .mode(0o666)
                        .open(&path_str)
                    {
                        Ok(f) => f,
                        Err(e) => {
                            self.error(&format!("{path_str}: {e}"));
                            return Ok(Err(1));
                        }
                    };
                    if let Err(c) = self.install_owned_fd(file, target_fd) {
                        return Ok(Err(c));
                    }
                    if let Err(c) = self.install_fd(target_fd, 2) {
                        return Ok(Err(c));
                    }
                }
                RedirKind::DupIn | RedirKind::DupOut => {
                    let spec = self.expand_string(&redir.target)?;
                    if spec == "-" {
                        if let Some(s) = saved.as_deref_mut()
                            && let Err(e) = s.save_once(self, target_fd)
                        {
                            self.error(&format!("redirect: {e}"));
                            return Ok(Err(1));
                        }
                        os::close(target_fd);
                        self.fds.user.remove(&target_fd);
                    } else {
                        let (num_str, move_fd) = match spec.strip_suffix('-') {
                            Some(prefix) => (prefix, true),
                            None => (spec.as_str(), false),
                        };
                        let Ok(src_fd) = num_str.parse::<i32>() else {
                            self.error(&format!("{spec}: ambiguous redirect"));
                            return Ok(Err(1));
                        };
                        if !is_user_open_fd(self, src_fd) {
                            self.error(&format!("{src_fd}: bad file descriptor"));
                            return Ok(Err(1));
                        }
                        if let Some(s) = saved.as_deref_mut() {
                            if let Err(e) = s.save_once(self, target_fd) {
                                self.error(&format!("redirect: {e}"));
                                return Ok(Err(1));
                            }
                            if move_fd && let Err(e) = s.save_once(self, src_fd) {
                                self.error(&format!("redirect: {e}"));
                                return Ok(Err(1));
                            }
                        }
                        if src_fd != target_fd {
                            if let Err(c) = self.install_fd(src_fd, target_fd) {
                                return Ok(Err(c));
                            }
                            if move_fd {
                                os::close(src_fd);
                                self.fds.user.remove(&src_fd);
                            }
                        } else {
                            self.fds.user.insert(target_fd);
                        }
                    }
                }
                RedirKind::HereDoc => {
                    let content = match redir.body.get() {
                        Some(word) => self.expand_string(word)?,
                        None => String::new(),
                    };
                    let file = match os::data_file(content.as_bytes()) {
                        Ok(f) => f,
                        Err(e) => {
                            self.error(&format!("here document: {e}"));
                            return Ok(Err(1));
                        }
                    };
                    if let Err(c) = self.install_owned_fd(file, target_fd) {
                        return Ok(Err(c));
                    }
                }
                RedirKind::HereString => {
                    let mut content = self.expand_string(&redir.target)?;
                    content.push('\n');
                    let file = match os::data_file(content.as_bytes()) {
                        Ok(f) => f,
                        Err(e) => {
                            self.error(&format!("here string: {e}"));
                            return Ok(Err(1));
                        }
                    };
                    if let Err(c) = self.install_owned_fd(file, target_fd) {
                        return Ok(Err(c));
                    }
                }
            }
        }
        Ok(Ok(()))
    }

    fn install_owned_fd(&mut self, file: File, dst: i32) -> Result<(), i32> {
        let src = file.as_raw_fd();
        if src == dst {
            // Keep the descriptor open by transferring ownership out of `File`.
            let _ = fe_ulib::poll::OwnedFd::from(file).into_raw_fd();
            self.fds.user.insert(dst);
            return Ok(());
        }
        self.install_fd(src, dst)
    }

    fn install_fd(&mut self, src: i32, dst: i32) -> Result<(), i32> {
        if src != dst
            && let Err(e) = os::dup2(src, dst)
        {
            self.error(&format!("dup2({src}, {dst}): {e}"));
            return Err(1);
        }
        self.fds.user.insert(dst);
        Ok(())
    }

    fn exec_compound(&mut self, body: &Compound, redirects: &[Redirect]) -> Exec<i32> {
        let mut saved = SavedFds::default();
        if !redirects.is_empty() {
            match self.apply_redirects(redirects, Some(&mut saved)) {
                Ok(Ok(())) => {}
                Ok(Err(code)) => {
                    saved.restore(self);
                    self.status = code;
                    return check_errexit(self, code);
                }
                Err(flow) => {
                    saved.restore(self);
                    return Err(flow);
                }
            }
        }

        let res = match body {
            Compound::Group(prog) => self.run_program(prog),
            Compound::Subshell(prog) => self.exec_subshell(prog),
            Compound::If {
                branches,
                otherwise,
            } => self.exec_if(branches, otherwise.as_ref()),
            Compound::Loop {
                until,
                condition,
                body,
            } => self.exec_loop(*until, condition, body),
            Compound::For { name, words, body } => self.exec_for(name, words.as_deref(), body),
            Compound::ForArith {
                init,
                condition,
                step,
                body,
            } => self.exec_for_arith(init, condition, step, body),
            Compound::Case { word, arms } => self.exec_case(word, arms),
            Compound::Cond(cond) => {
                let code = self.eval_cond_status(cond)?;
                self.status = code;
                check_errexit(self, code)
            }
            Compound::Arith(word) => {
                let val = self.arithmetic(word)?;
                let code = i32::from(val == 0);
                self.status = code;
                check_errexit(self, code)
            }
        };

        if !redirects.is_empty() {
            saved.restore(self);
        }
        res
    }

    fn exec_subshell(&mut self, prog: &Program) -> Exec<i32> {
        let monitor = self.option(Opt::Monitor) && self.terminal.is_some();
        let pgid_opt = monitor.then_some(0);
        let child = self.spawn_subshell_program(prog, None, None, None, pgid_opt, monitor)?;
        let pid = child.id() as i32;
        let pgid = if monitor { pid } else { 0 };
        let codes = self.wait_foreground_pipeline(pgid, &[pid], "(subshell)")?;
        let code = codes.first().copied().unwrap_or(0);
        self.status = code;
        check_errexit(self, code)
    }

    fn exec_if(
        &mut self,
        branches: &[(Program, Program)],
        otherwise: Option<&Program>,
    ) -> Exec<i32> {
        for (cond, body) in branches {
            self.errexit_suppressed += 1;
            let cond_res = self.run_program(cond);
            self.errexit_suppressed -= 1;
            let cond_code = cond_res?;
            if cond_code == 0 {
                return self.run_program(body);
            }
        }
        if let Some(else_body) = otherwise {
            return self.run_program(else_body);
        }
        self.status = 0;
        Ok(0)
    }

    fn exec_loop(&mut self, until: bool, condition: &Program, body: &Program) -> Exec<i32> {
        self.loop_depth += 1;
        let mut last = 0;
        let result = loop {
            if let Err(flow) = self.run_pending_traps() {
                break Err(flow);
            }
            self.errexit_suppressed += 1;
            let cond_res = self.run_program(condition);
            self.errexit_suppressed -= 1;
            let cond_code = match cond_res {
                Ok(c) => c,
                Err(Flow::Break(n)) => {
                    break if n <= 1 {
                        Ok(last)
                    } else {
                        Err(Flow::Break(n - 1))
                    };
                }
                Err(Flow::Continue(n)) => {
                    if n <= 1 {
                        continue;
                    }
                    break Err(Flow::Continue(n - 1));
                }
                Err(other) => break Err(other),
            };
            let keep = if until {
                cond_code != 0
            } else {
                cond_code == 0
            };
            if !keep {
                break Ok(last);
            }
            match self.run_program(body) {
                Ok(c) => last = c,
                Err(Flow::Break(n)) => {
                    break if n <= 1 {
                        Ok(0)
                    } else {
                        Err(Flow::Break(n - 1))
                    };
                }
                Err(Flow::Continue(n)) => {
                    if n <= 1 {
                        last = 0;
                        continue;
                    }
                    break Err(Flow::Continue(n - 1));
                }
                Err(other) => break Err(other),
            }
        };
        self.loop_depth -= 1;
        if let Ok(code) = result {
            self.status = code;
        }
        result
    }

    fn exec_for(&mut self, name: &str, words: Option<&[Word]>, body: &Program) -> Exec<i32> {
        let items = match words {
            Some(list) => self.expand_words(list)?,
            None => self.params.clone(),
        };
        self.loop_depth += 1;
        let mut last = 0;
        let mut result = Ok(0);
        for item in items {
            if let Err(flow) = self.run_pending_traps() {
                result = Err(flow);
                break;
            }
            if let Err(flow) = self.set_var(name, item) {
                result = Err(flow);
                break;
            }
            match self.run_program(body) {
                Ok(c) => {
                    last = c;
                    result = Ok(c);
                }
                Err(Flow::Break(n)) => {
                    result = if n <= 1 {
                        Ok(0)
                    } else {
                        Err(Flow::Break(n - 1))
                    };
                    break;
                }
                Err(Flow::Continue(n)) => {
                    if n <= 1 {
                        last = 0;
                        result = Ok(0);
                        continue;
                    }
                    result = Err(Flow::Continue(n - 1));
                    break;
                }
                Err(other) => {
                    result = Err(other);
                    break;
                }
            }
        }
        self.loop_depth -= 1;
        if let Ok(code) = result {
            self.status = code;
            let _ = last;
        }
        result
    }

    fn exec_for_arith(
        &mut self,
        init: &Word,
        condition: &Word,
        step: &Word,
        body: &Program,
    ) -> Exec<i32> {
        let init_text = self.expand_string(init)?;
        if !init_text.trim().is_empty() {
            self.arithmetic_text(&init_text)?;
        }
        self.loop_depth += 1;
        let mut last = 0;
        let result = loop {
            if let Err(flow) = self.run_pending_traps() {
                break Err(flow);
            }
            let cond_text = match self.expand_string(condition) {
                Ok(t) => t,
                Err(flow) => break Err(flow),
            };
            if !cond_text.trim().is_empty() {
                match self.arithmetic_text(&cond_text) {
                    Ok(0) => break Ok(last),
                    Ok(_) => {}
                    Err(flow) => break Err(flow),
                }
            }
            match self.run_program(body) {
                Ok(c) => last = c,
                Err(Flow::Break(n)) => {
                    break if n <= 1 {
                        Ok(0)
                    } else {
                        Err(Flow::Break(n - 1))
                    };
                }
                Err(Flow::Continue(n)) => {
                    if n > 1 {
                        break Err(Flow::Continue(n - 1));
                    }
                    last = 0;
                }
                Err(other) => break Err(other),
            }
            let step_text = match self.expand_string(step) {
                Ok(t) => t,
                Err(flow) => break Err(flow),
            };
            if !step_text.trim().is_empty()
                && let Err(flow) = self.arithmetic_text(&step_text)
            {
                break Err(flow);
            }
        };
        self.loop_depth -= 1;
        if let Ok(code) = result {
            self.status = code;
        }
        result
    }

    fn exec_case(&mut self, word: &Word, arms: &[CaseArm]) -> Exec<i32> {
        let value = self.expand_string(word)?;
        let nocase = self.option(Opt::Nocasematch);
        let mut status = 0;
        let mut fallthrough = false;
        for arm in arms {
            let matched = if fallthrough {
                true
            } else {
                let mut found = false;
                for pat_word in &arm.patterns {
                    let pat = self.expand_pattern(pat_word)?.nocase(nocase);
                    if pat.matches(&value) {
                        found = true;
                        break;
                    }
                }
                found
            };
            if matched {
                fallthrough = false;
                status = self.run_program(&arm.body)?;
                match arm.end {
                    CaseEnd::Break => break,
                    CaseEnd::FallThrough => fallthrough = true,
                    CaseEnd::Continue => {}
                }
            }
        }
        self.status = status;
        Ok(status)
    }

    fn eval_cond_status(&mut self, cond: &Cond) -> Exec<i32> {
        match cond {
            Cond::Word(w) => Ok(i32::from(self.expand_string(w)?.is_empty())),
            Cond::Not(inner) => {
                let s = self.eval_cond_status(inner)?;
                Ok(match s {
                    0 => 1,
                    1 => 0,
                    other => other,
                })
            }
            Cond::And(a, b) => {
                let sa = self.eval_cond_status(a)?;
                if sa != 0 {
                    Ok(sa)
                } else {
                    self.eval_cond_status(b)
                }
            }
            Cond::Or(a, b) => {
                let sa = self.eval_cond_status(a)?;
                if sa == 0 {
                    Ok(0)
                } else if sa == 2 {
                    Ok(2)
                } else {
                    self.eval_cond_status(b)
                }
            }
            Cond::Unary(op, word) => {
                let val = self.expand_string(word)?;
                let ok = self.eval_unary_cond(op, &val)?;
                Ok(i32::from(!ok))
            }
            Cond::Binary(lhs, op, rhs) => self.eval_binary_cond(lhs, op, rhs),
        }
    }

    fn eval_unary_cond(&mut self, op: &str, val: &str) -> Exec<bool> {
        Ok(match op {
            "-z" => val.is_empty(),
            "-n" => !val.is_empty(),
            "-v" => {
                if let Some((name, rest)) = val.split_once('[')
                    && let Some(idx_str) = rest.strip_suffix(']')
                {
                    if idx_str == "@" || idx_str == "*" {
                        self.vars
                            .get(name)
                            .is_some_and(|v| !v.elements().is_empty())
                    } else {
                        let idx = self.arithmetic_text(idx_str)?;
                        self.vars.element(name, idx).is_some()
                    }
                } else {
                    self.vars.value(val).is_some()
                }
            }
            "-o" => SET_OPTIONS
                .iter()
                .find_map(|&(name, _, opt)| (name == val).then(|| self.option(opt)))
                .unwrap_or(false),
            "-e" | "-a" => fs::metadata(val).is_ok(),
            "-f" => fs::metadata(val).is_ok_and(|m| m.is_file()),
            "-d" => fs::metadata(val).is_ok_and(|m| m.is_dir()),
            "-L" | "-h" => fs::symlink_metadata(val).is_ok_and(|m| m.is_symlink()),
            "-s" => fs::metadata(val).is_ok_and(|m| m.len() > 0),
            "-r" => fs::metadata(val).is_ok_and(|m| can_access(&m, 4, false)),
            "-w" => fs::metadata(val).is_ok_and(|m| can_access(&m, 2, false)),
            "-x" => fs::metadata(val).is_ok_and(|m| can_access(&m, 1, true)),
            "-b" => fs::metadata(val).is_ok_and(|m| m.file_type().kind() == AbiFileType::BlockDev),
            "-c" => fs::metadata(val).is_ok_and(|m| m.file_type().kind() == AbiFileType::CharDev),
            "-p" => fs::metadata(val).is_ok_and(|m| m.file_type().kind() == AbiFileType::Pipe),
            "-S" => fs::metadata(val).is_ok_and(|m| m.file_type().kind() == AbiFileType::Socket),
            "-u" => fs::metadata(val).is_ok_and(|m| m.mode() & 0o4000 != 0),
            "-g" => fs::metadata(val).is_ok_and(|m| m.mode() & 0o2000 != 0),
            "-k" => fs::metadata(val).is_ok_and(|m| m.mode() & 0o1000 != 0),
            "-O" => fs::metadata(val).is_ok_and(|m| m.uid() == process::getuid()),
            "-G" => fs::metadata(val).is_ok_and(|m| m.gid() == process::getgid()),
            "-t" => val
                .parse::<i32>()
                .is_ok_and(|fd| fe_ulib::term::is_terminal(&fd)),
            _ => {
                self.error(&format!("conditional unary operator expected: {op}"));
                return Err(Flow::Abort(2));
            }
        })
    }

    fn eval_binary_cond(&mut self, lhs: &Word, op: &str, rhs: &Word) -> Exec<i32> {
        let nocase = self.option(Opt::Nocasematch);
        match op {
            "==" | "=" => {
                let left = self.expand_string(lhs)?;
                let pat = self.expand_pattern(rhs)?.nocase(nocase);
                Ok(i32::from(!pat.matches(&left)))
            }
            "!=" => {
                let left = self.expand_string(lhs)?;
                let pat = self.expand_pattern(rhs)?.nocase(nocase);
                Ok(i32::from(pat.matches(&left)))
            }
            "=~" => {
                let left = self.expand_string(lhs)?;
                let pat = self.expand_regex(rhs)?;
                let flags = Flags {
                    case_insensitive: nocase,
                    multiline: false,
                    dot_all: false,
                };
                let Ok(re) = Regex::with_flags(&pat, flags) else {
                    return Ok(2);
                };
                if let Some(caps) = re.captures(&left) {
                    let mut map = BTreeMap::new();
                    for i in 0..=re.group_count() {
                        if let Some(m) = caps.get(i) {
                            map.insert(i as i64, m.as_str().into());
                        }
                    }
                    let _ = self.vars.set_array("BASH_REMATCH", map);
                    Ok(0)
                } else {
                    let _ = self.vars.unset("BASH_REMATCH");
                    Ok(1)
                }
            }
            "<" => {
                let l = self.expand_string(lhs)?;
                let r = self.expand_string(rhs)?;
                Ok(i32::from(!(l < r)))
            }
            ">" => {
                let l = self.expand_string(lhs)?;
                let r = self.expand_string(rhs)?;
                Ok(i32::from(!(l > r)))
            }
            "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" => {
                let l = self.arithmetic(lhs)?;
                let r = self.arithmetic(rhs)?;
                let ok = match op {
                    "-eq" => l == r,
                    "-ne" => l != r,
                    "-lt" => l < r,
                    "-le" => l <= r,
                    "-gt" => l > r,
                    "-ge" => l >= r,
                    _ => false,
                };
                Ok(i32::from(!ok))
            }
            "-ef" => {
                let l = self.expand_string(lhs)?;
                let r = self.expand_string(rhs)?;
                let ok = match (fs::metadata(&l), fs::metadata(&r)) {
                    (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
                    _ => false,
                };
                Ok(i32::from(!ok))
            }
            "-nt" => {
                let l = self.expand_string(lhs)?;
                let r = self.expand_string(rhs)?;
                let ok = match (fs::metadata(&l), fs::metadata(&r)) {
                    (Ok(a), Ok(b)) => match (a.modified(), b.modified()) {
                        (Ok(ta), Ok(tb)) => ta.unix_nanos() > tb.unix_nanos(),
                        _ => false,
                    },
                    (Ok(_), Err(_)) => true,
                    _ => false,
                };
                Ok(i32::from(!ok))
            }
            "-ot" => {
                let l = self.expand_string(lhs)?;
                let r = self.expand_string(rhs)?;
                let ok = match (fs::metadata(&l), fs::metadata(&r)) {
                    (Ok(a), Ok(b)) => match (a.modified(), b.modified()) {
                        (Ok(ta), Ok(tb)) => ta.unix_nanos() < tb.unix_nanos(),
                        _ => false,
                    },
                    (Err(_), Ok(_)) => true,
                    _ => false,
                };
                Ok(i32::from(!ok))
            }
            _ => {
                self.error(&format!("conditional binary operator expected: {op}"));
                Err(Flow::Abort(2))
            }
        }
    }
}

fn print_timing(start: Instant, cpu_start: time::Duration) {
    let real = start.elapsed();
    let user = time::process_cpu_time().saturating_sub(cpu_start);
    let fmt_dur = |d: time::Duration| {
        let secs = d.as_secs();
        let mins = secs / 60;
        let rem = secs % 60;
        let ms = d.subsec_millis();
        format!("{mins}m{rem}.{ms:03}s")
    };
    let text = format!(
        "\nreal\t{}\nuser\t{}\nsys\t0m0.000s\n",
        fmt_dur(real),
        fmt_dur(user)
    );
    let _ = os::write_all(2, text.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse;

    #[test]
    fn subshell_wire_round_trip_preserves_state_and_resets_interactive() {
        let mut shell = Shell::new("mysh".into());
        shell.vars.set("FOO", "bar".into()).unwrap();
        shell.params = vec!["one".into(), "two".into()];
        shell.opts.set(Opt::Errexit, true);
        shell.opts.set(Opt::Interactive, true);
        shell.opts.set(Opt::Monitor, true);
        shell.status = 42;
        shell
            .traps
            .set(TRAP_EXIT, crate::trap::TrapAction::Run("x=1".into()))
            .unwrap();
        shell
            .traps
            .set(fe_ulib::signal::SIGINT, crate::trap::TrapAction::Ignore)
            .unwrap();
        let prog = parse("a=1").unwrap();

        let bytes = serialize_subshell(&shell, &prog);
        let (restored, back_prog) = deserialize_subshell(&bytes).unwrap();
        assert_eq!(back_prog, prog);
        assert_eq!(restored.vars.value("FOO"), Some("bar"));
        assert_eq!(restored.params, vec!["one", "two"]);
        assert_eq!(restored.name, "mysh");
        assert!(restored.option(Opt::Errexit));
        assert!(!restored.option(Opt::Interactive));
        assert!(!restored.option(Opt::Monitor));
        assert_eq!(restored.status, 42);
        assert_eq!(restored.pid, shell.pid);
        // EXIT trap is not inherited, ignored SIGINT is inherited.
        assert_eq!(restored.traps.get(TRAP_EXIT), None);
        assert_eq!(
            restored.traps.get(fe_ulib::signal::SIGINT),
            Some(&crate::trap::TrapAction::Ignore)
        );
    }

    #[test]
    fn maybe_run_subshell_executes_serialized_program() {
        let _guard = crate::TEST_PROCESS_LOCK.lock().unwrap();
        let mut shell = Shell::new("sh".into());
        shell.vars.set("X", "9".into()).unwrap();
        let prog = parse("(( X == 9 ))").unwrap();
        let payload = serialize_subshell(&shell, &prog);
        let file = os::data_file(&payload).unwrap();
        // Transfer ownership to a raw fd that maybe_run_subshell will close.
        let raw_fd = fe_ulib::poll::OwnedFd::from(file).into_raw_fd();
        let code = maybe_run_subshell(&["sh".into(), SUBSHELL_FLAG.into(), raw_fd.to_string()]);
        assert_eq!(code, Some(0));
    }

    #[test]
    fn find_in_path_locates_standard_binaries() {
        let shell = Shell::new("sh".into());
        assert!(shell.find_in_path("/bin/sh").is_some());
        assert!(
            shell
                .find_in_path("definitely_nonexistent_cmd_xyz")
                .is_none()
        );
    }

    #[test]
    fn saved_temp_vars_preserves_enclosing_function_scope_for_local() {
        let mut shell = Shell::new("sh".into());
        shell.vars.set("FOO", "outer".into()).unwrap();
        let mut arr = BTreeMap::new();
        arr.insert(0, "a0".into());
        arr.insert(2, "a2".into());
        shell.vars.set_array("ARR", arr).unwrap();

        // Inside a function scope, prefix assignments must not create a transient
        // scope that swallows `local` declarations.
        shell.vars.push_scope();
        let guard = SavedTempVars::install(
            &mut shell,
            &[
                ("FOO".into(), "1".into()),
                ("FOO".into(), "1b".into()),
                ("TEMP".into(), "tmp".into()),
                ("ARR".into(), "scalar_tmp".into()),
            ],
        )
        .unwrap();
        assert_eq!(shell.vars.value("FOO"), Some("1b"));
        assert!(shell.vars.get("FOO").is_some_and(|v| v.exported));
        assert_eq!(shell.vars.value("TEMP"), Some("tmp"));
        assert_eq!(shell.vars.value("ARR"), Some("scalar_tmp"));

        // Simulate `local x=2` executing inside `dispatch_declaration`.
        shell.vars.make_local("x").unwrap();
        shell.vars.set("x", "2".into()).unwrap();
        guard.restore(&mut shell);

        // `x` survives in the function scope while prefix variables restore cleanly.
        assert_eq!(shell.vars.value("x"), Some("2"));
        assert_eq!(shell.vars.value("FOO"), Some("outer"));
        assert!(shell.vars.get("FOO").is_some_and(|v| !v.exported));
        assert!(shell.vars.get("TEMP").is_none());
        assert_eq!(shell.vars.element("ARR", 0), Some("a0"));
        assert_eq!(shell.vars.element("ARR", 2), Some("a2"));

        // Leaving the function cleans up `x`.
        shell.vars.pop_scope();
        assert!(shell.vars.get("x").is_none());

        // Outside a function, `make_local` still fails even with active prefix vars.
        let guard = SavedTempVars::install(&mut shell, &[("FOO".into(), "9".into())]).unwrap();
        assert!(shell.vars.make_local("bad").is_err());
        guard.restore(&mut shell);
        assert_eq!(shell.vars.value("FOO"), Some("outer"));

        // Readonly prefix variable fails and rolls back prior prefix assignments.
        shell.vars.set("RO", "fixed".into()).unwrap();
        shell.vars.set_readonly("RO");
        let err = SavedTempVars::install(
            &mut shell,
            &[
                ("FOO".into(), "changed".into()),
                ("RO".into(), "nope".into()),
            ],
        );
        assert!(err.is_err());
        assert_eq!(shell.vars.value("FOO"), Some("outer"));
    }

    #[test]
    fn exec_operand_detection_distinguishes_redirection_only_forms() {
        let vecs = |s: &[&str]| s.iter().map(|v| (*v).to_string()).collect::<Vec<_>>();
        assert!(!exec_has_command_operand(&vecs(&[])));
        assert!(!exec_has_command_operand(&vecs(&["--"])));
        assert!(!exec_has_command_operand(&vecs(&["-c", "-l"])));
        assert!(!exec_has_command_operand(&vecs(&["-a", "myname"])));
        assert!(exec_has_command_operand(&vecs(&["/usr/bin/env"])));
        assert!(exec_has_command_operand(&vecs(&["--", "/usr/bin/env"])));
        assert!(exec_has_command_operand(&vecs(&[
            "-a",
            "myname",
            "/usr/bin/env"
        ])));
    }

    #[test]
    fn expand_decl_args_for_trace_evaluates_side_effects_once() {
        let mut shell = Shell::new("sh".into());
        shell.vars.set("n", "0".into()).unwrap();
        let prog = parse("export FOO=$((n+=1))").unwrap();
        let Command::Simple(simple) = &prog.items[0].list.first.commands[0] else {
            panic!("expected simple command");
        };
        let (expanded, traced) = shell.expand_decl_args_for_trace(&simple.args[1..]).unwrap();
        assert_eq!(traced, vec!["FOO=1".to_string()]);
        assert_eq!(shell.vars.value("n"), Some("1"));
        // Re-expanding the pre-expanded Assign value must not increment `n` again.
        let Arg::Assign(assign) = &expanded[0] else {
            panic!("expected Assign arg");
        };
        let AssignValue::Scalar(word) = &assign.value else {
            panic!("expected scalar value");
        };
        assert_eq!(shell.expand_assignment(word).unwrap(), "1");
        assert_eq!(shell.vars.value("n"), Some("1"));
    }
}
