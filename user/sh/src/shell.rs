//! The state of a running shell.

use alloc::collections::{BTreeMap, BTreeSet};
use fe_ulib::prelude::*;
use fe_ulib::time::Instant;
use fe_ulib::{env, fs, process, rand, sys};

use crate::ast::Function;
use crate::jobs::Jobs;
use crate::os::{self, Descriptors};
use crate::trap::Traps;
use crate::vars::Vars;

/// Why execution leaves the normal order of commands.
#[derive(Debug, Clone, PartialEq)]
pub enum Flow {
    /// The shell is to end with this status.
    Exit(i32),
    /// `return`
    Return(i32),
    /// `break n`
    Break(u32),
    /// `continue n`
    Continue(u32),
    /// An error that ends a script, or the current line of an interactive
    /// shell.
    Abort(i32),
    /// Ctrl-C: give up the current command line.
    Interrupt,
}

/// The result of running something: its exit status, or a change of course.
pub type Exec<T = i32> = core::result::Result<T, Flow>;

/// The settings of `set` and `shopt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opt {
    /// `-e`
    Errexit,
    /// `-u`
    Nounset,
    /// `-x`
    Xtrace,
    /// `-o pipefail`
    Pipefail,
    /// `-f`
    Noglob,
    /// `-n`
    Noexec,
    /// `-a`
    Allexport,
    /// `-b`
    Notify,
    /// `-v`
    Verbose,
    /// `-C`
    Noclobber,
    /// `-m`
    Monitor,
    /// `-o ignoreeof`
    Ignoreeof,
    /// Set by `-i` or a terminal.
    Interactive,
    /// A login shell.
    Login,
    /// `shopt nullglob`
    Nullglob,
    /// `shopt dotglob`
    Dotglob,
    /// `shopt nocasematch`
    Nocasematch,
}

/// Names and letters of the options of `set`.
pub const SET_OPTIONS: &[(&str, Option<char>, Opt)] = &[
    ("allexport", Some('a'), Opt::Allexport),
    ("errexit", Some('e'), Opt::Errexit),
    ("ignoreeof", None, Opt::Ignoreeof),
    ("monitor", Some('m'), Opt::Monitor),
    ("noclobber", Some('C'), Opt::Noclobber),
    ("noexec", Some('n'), Opt::Noexec),
    ("noglob", Some('f'), Opt::Noglob),
    ("notify", Some('b'), Opt::Notify),
    ("nounset", Some('u'), Opt::Nounset),
    ("pipefail", None, Opt::Pipefail),
    ("verbose", Some('v'), Opt::Verbose),
    ("xtrace", Some('x'), Opt::Xtrace),
];

/// Names of the options of `shopt`.
pub const SHOPT_OPTIONS: &[(&str, Opt)] = &[
    ("dotglob", Opt::Dotglob),
    ("nocasematch", Opt::Nocasematch),
    ("nullglob", Opt::Nullglob),
];

/// A set of options.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options(pub u32);

impl Options {
    /// Is the option on.
    pub fn get(self, opt: Opt) -> bool {
        self.0 & (1 << opt as u32) != 0
    }

    /// Turn an option on or off.
    pub fn set(&mut self, opt: Opt, on: bool) {
        if on {
            self.0 |= 1 << opt as u32;
        } else {
            self.0 &= !(1 << opt as u32);
        }
    }
}

/// Everything a shell knows.
pub struct Shell {
    /// Variables.
    pub vars: Vars,
    /// Functions by name.
    pub functions: BTreeMap<String, Rc<Function>>,
    /// Aliases.
    pub aliases: BTreeMap<String, String>,
    /// `$1` and the following.
    pub params: Vec<String>,
    /// `$0`
    pub name: String,
    /// Settings.
    pub opts: Options,
    /// `$?`
    pub status: i32,
    /// `$!`
    pub last_background: Option<i32>,
    /// `$$`
    pub pid: i32,
    /// The script or startup file being read, for messages.
    pub script: Option<String>,
    /// The line of the current command.
    pub line: u32,
    /// Loops around the current command.
    pub loop_depth: u32,
    /// Functions around the current command.
    pub function_depth: u32,
    /// Sourced files around the current command.
    pub source_depth: u32,
    /// Above zero where `set -e` does not apply.
    pub errexit_suppressed: u32,
    /// Trap actions and signal settings.
    pub traps: Traps,
    /// Background and stopped jobs.
    pub jobs: Jobs,
    /// The terminal and our process group, with job control.
    pub terminal: Option<(i32, i32)>,
    /// Descriptor bookkeeping.
    pub fds: Descriptors,
    /// The program to start for subshells.
    pub self_path: String,
    /// When the shell started, for `SECONDS`.
    pub started: Instant,
    /// The status of the last command substitution of the current command.
    pub substitution_status: Option<i32>,
    /// `PIPESTATUS`
    pub pipe_status: Vec<i32>,
    /// Where `getopts` is inside the current argument.
    pub getopts_offset: usize,
    /// Lines typed by the user.
    pub history: crate::interactive::history::History,
    /// Names of `trap` actions that are being run.
    pub running_traps: BTreeSet<i32>,
    /// True once a warning about stopped jobs has been given.
    pub warned_stopped: bool,
}

/// The longest chain of function calls and sourced files.
pub const MAX_CALL_DEPTH: u32 = 500;

fn own_path() -> String {
    #[cfg(not(target_os = "none"))]
    if let Ok(path) = fs::read_link("/proc/self/exe") {
        return path;
    }
    "/bin/sh".into()
}

impl Shell {
    /// A shell with the variables of its environment.
    pub fn new(name: String) -> Shell {
        let mut shell = Shell {
            vars: Vars::default(),
            functions: BTreeMap::new(),
            aliases: BTreeMap::new(),
            params: Vec::new(),
            name,
            opts: Options::default(),
            status: 0,
            last_background: None,
            pid: process::id() as i32,
            script: None,
            line: 0,
            loop_depth: 0,
            function_depth: 0,
            source_depth: 0,
            errexit_suppressed: 0,
            traps: Traps::default(),
            jobs: Jobs::default(),
            terminal: None,
            fds: Descriptors::inherited(),
            self_path: own_path(),
            started: Instant::now(),
            substitution_status: None,
            pipe_status: vec![0],
            getopts_offset: 0,
            history: Default::default(),
            running_traps: BTreeSet::new(),
            warned_stopped: false,
        };
        shell.initial_variables();
        shell
    }

    fn initial_variables(&mut self) {
        for (name, value) in env::vars() {
            if crate::parse::is_name(&name) && self.vars.set(&name, value).is_ok() {
                self.vars.set_exported(&name, true);
            }
        }
        let mut set = |name: &str, value: String| {
            let _ = self.vars.set(name, value);
        };
        set("IFS", " \t\n".into());
        set("OPTIND", "1".into());
        set("PPID", process::parent_id().to_string());
        set("UID", process::getruid().to_string());
        set("EUID", process::getuid().to_string());
        set("PS4", "+ ".into());
        if let Ok(name) = sys::hostname() {
            set("HOSTNAME", name);
        }
        if self.vars.value("PATH").is_none() {
            let _ = self.vars.set("PATH", "/bin".into());
        }
        // Keep the inherited PWD only if it names this directory.
        let current = env::current_dir().ok();
        let same = |a: &str| {
            let (Ok(a), Ok(b)) = (fs::metadata(a), fs::metadata(".")) else {
                return false;
            };
            a.ino() == b.ino() && a.dev() == b.dev()
        };
        let keep = self
            .vars
            .value("PWD")
            .is_some_and(|p| p.starts_with('/') && same(p));
        if !keep && let Some(current) = current {
            let _ = self.vars.set("PWD", current);
        }
        self.vars.set_exported("PWD", true);
    }

    /// True if the option is on.
    pub fn option(&self, opt: Opt) -> bool {
        self.opts.get(opt)
    }

    /// True if a person is at the other end.
    pub fn interactive(&self) -> bool {
        self.opts.get(Opt::Interactive)
    }

    /// The beginning of an error message: who and where.
    pub fn prefix(&self) -> String {
        match &self.script {
            Some(script) => format!("{script}: line {}", self.line),
            None if self.interactive() => "sh".into(),
            None => format!("{}: line {}", self.name, self.line.max(1)),
        }
    }

    /// Report an error.
    pub fn error(&self, message: &str) {
        os::warn(&format!("{}: {message}", self.prefix()));
    }

    /// Report an error that ends a script: a bad expansion, a broken special
    /// builtin or a change to a read-only variable.
    pub fn fatal(&self, message: &str, status: i32) -> Flow {
        self.error(message);
        Flow::Abort(status)
    }

    /// The value of a parameter other than `@` and `*`.
    pub fn lookup(&self, name: &str) -> Option<String> {
        if let Some(first) = name.chars().next()
            && first.is_ascii_digit()
        {
            let n: usize = name.parse().ok()?;
            return match n {
                0 => Some(self.name.clone()),
                _ => self.params.get(n - 1).cloned(),
            };
        }
        match name {
            "#" => return Some(self.params.len().to_string()),
            "?" => return Some(self.status.to_string()),
            "$" => return Some(self.pid.to_string()),
            "!" => return self.last_background.map(|p| p.to_string()),
            "-" => return Some(self.option_letters()),
            _ => {}
        }
        if let Some(v) = self.vars.value(name) {
            return Some(v.into());
        }
        if self.vars.get(name).is_some() {
            return None;
        }
        match name {
            "LINENO" => Some(self.line.to_string()),
            "SECONDS" => Some(self.started.elapsed().as_secs().to_string()),
            "RANDOM" => Some(rand::below(32768).to_string()),
            _ => None,
        }
    }

    /// The value of `$-`.
    pub fn option_letters(&self) -> String {
        let mut letters: String = SET_OPTIONS
            .iter()
            .filter_map(|&(_, letter, opt)| letter.filter(|_| self.opts.get(opt)))
            .collect();
        if self.interactive() {
            letters.push('i');
        }
        letters
    }

    /// The characters that split words.
    pub fn ifs(&self) -> String {
        match self.vars.get("IFS") {
            Some(v) => v.scalar().unwrap_or(" \t\n").into(),
            None => " \t\n".into(),
        }
    }

    /// Assign a variable as a command does.
    pub fn set_var(&mut self, name: &str, value: String) -> Exec<()> {
        let result = self.vars.set(name, value);
        self.after_set(name, result)
    }

    /// Finish an assignment: report a failure, apply `set -a`.
    pub fn after_set(&mut self, name: &str, result: Result<(), String>) -> Exec<()> {
        match result {
            Ok(()) => {
                if self.option(Opt::Allexport) {
                    self.vars.set_exported(name, true);
                }
                if name == "OPTIND" {
                    self.getopts_offset = 0;
                }
                Ok(())
            }
            Err(message) => Err(self.fatal(&message, 1)),
        }
    }

    /// The home directory.
    pub fn home(&self) -> String {
        self.vars.value("HOME").unwrap_or("/").into()
    }

    /// The logical working directory.
    pub fn pwd(&self) -> String {
        match self.vars.value("PWD") {
            Some(p) if p.starts_with('/') => p.into(),
            _ => env::current_dir().unwrap_or_else(|_| "/".into()),
        }
    }
}
