//! Signal handling and `trap` actions.

use alloc::collections::BTreeMap;
use fe_ulib::prelude::*;
use fe_ulib::signal::{
    self, NSIG, SIGABRT, SIGCHLD, SIGHUP, SIGINT, SIGKILL, SIGQUIT, SIGSTOP, SIGTERM, SIGTSTP,
    SIGTTIN, SIGTTOU,
};

use crate::shell::{Exec, Flow, Shell};

/// Pseudo-signal number for the `EXIT` trap.
pub const TRAP_EXIT: i32 = 0;

/// Configured action for a signal or pseudo-signal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrapAction {
    /// Ignore the signal (`trap '' SIG`).
    Ignore,
    /// Execute the given shell command string when triggered.
    Run(String),
}

/// Active trap actions indexed by signal number (`TRAP_EXIT` = 0).
#[derive(Debug, Default, Clone)]
pub struct Traps {
    actions: BTreeMap<i32, TrapAction>,
    /// Saved pre-trap exit status while a trap action is actively running.
    exit_status: Option<i32>,
}

fn is_valid_signal(sig: i32) -> bool {
    sig == TRAP_EXIT || (sig > 0 && sig < NSIG)
}

fn is_untrappable(sig: i32) -> bool {
    sig == SIGKILL || sig == SIGSTOP
}

impl Traps {
    /// True if no traps are installed.
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }

    /// Look up the configured action for `sig`.
    pub fn get(&self, sig: i32) -> Option<&TrapAction> {
        self.actions.get(&sig)
    }

    /// Iterate over all installed traps in signal order.
    pub fn iter(&self) -> impl Iterator<Item = (i32, &TrapAction)> {
        self.actions.iter().map(|(&sig, action)| (sig, action))
    }

    /// Return the canonical name for `sig` (`EXIT` for `0`, or the signal name
    /// without the `SIG` prefix).
    pub fn signal_name(sig: i32) -> Option<&'static str> {
        if sig == TRAP_EXIT {
            return Some("EXIT");
        }
        if sig > 0 && sig < NSIG {
            let name = signal::signal_name(sig);
            if !name.is_empty() && name != "?" && name != "UNKNOWN" {
                return Some(name);
            }
        }
        None
    }

    /// Parse a signal specification such as `EXIT`, `0`, `INT`, `SIGINT`, or
    /// `TERM`.
    pub fn parse_signal(spec: &str) -> Option<i32> {
        if spec.is_empty() {
            return None;
        }
        if spec.bytes().all(|b| b.is_ascii_digit()) {
            let sig: i32 = spec.parse().ok()?;
            return (sig == TRAP_EXIT || Self::signal_name(sig).is_some()).then_some(sig);
        }
        let upper = spec.to_ascii_uppercase();
        let trimmed = upper.strip_prefix("SIG").unwrap_or(&upper);
        match trimmed {
            "EXIT" => return Some(TRAP_EXIT),
            "CLD" => return Some(SIGCHLD),
            "IOT" => return Some(SIGABRT),
            _ => {}
        }
        (1..NSIG).find(|&sig| Self::signal_name(sig) == Some(trimmed))
    }

    /// Install a trap action for `sig`.
    pub fn set(&mut self, sig: i32, action: TrapAction) -> Result<(), String> {
        if !is_valid_signal(sig) {
            return Err(format!("{sig}: invalid signal specification"));
        }
        if is_untrappable(sig) {
            let name = Self::signal_name(sig).unwrap_or("signal");
            return Err(format!("{name}: cannot trap signal"));
        }
        self.actions.insert(sig, action);
        Ok(())
    }

    /// Reset `sig` back to its default disposition.
    pub fn clear(&mut self, sig: i32) -> Result<(), String> {
        if !is_valid_signal(sig) {
            return Err(format!("{sig}: invalid signal specification"));
        }
        self.actions.remove(&sig);
        Ok(())
    }

    /// Signal numbers currently set to `TrapAction::Ignore` (excluding `EXIT`).
    pub(crate) fn ignored_signals(&self) -> Vec<i32> {
        self.actions
            .iter()
            .filter_map(|(&sig, action)| {
                (sig != TRAP_EXIT && *action == TrapAction::Ignore).then_some(sig)
            })
            .collect()
    }

    /// Record inherited ignored signals inside a subshell.
    pub(crate) fn install_ignored(&mut self, signals: &[i32]) {
        for &sig in signals {
            if sig > 0 && sig < NSIG && !is_untrappable(sig) {
                self.actions.insert(sig, TrapAction::Ignore);
            }
        }
    }

    /// Saved pre-trap exit status while a trap action is actively executing.
    pub fn active_exit_status(&self) -> Option<i32> {
        self.exit_status
    }

    /// Replace the active pre-trap exit status and return the prior value.
    pub(crate) fn set_active_exit_status(&mut self, status: Option<i32>) -> Option<i32> {
        core::mem::replace(&mut self.exit_status, status)
    }
}

impl Shell {
    /// Install or clear a trap action and update OS signal disposition.
    pub fn set_trap(&mut self, sig: i32, action: Option<TrapAction>) -> Exec<()> {
        if !is_valid_signal(sig) {
            return Err(self.fatal(&format!("trap: {sig}: invalid signal specification"), 1));
        }
        if is_untrappable(sig) && action.is_some() {
            let name = Traps::signal_name(sig).unwrap_or("signal");
            return Err(self.fatal(&format!("trap: {name}: cannot trap signal"), 1));
        }

        if sig != TRAP_EXIT {
            let os_res = match &action {
                Some(TrapAction::Ignore) => signal::ignore(sig),
                Some(TrapAction::Run(_)) => signal::notify(sig),
                None => {
                    if self.interactive() && matches!(sig, SIGQUIT | SIGTSTP | SIGTTIN | SIGTTOU) {
                        signal::ignore(sig)
                    } else if self.interactive() && sig == SIGINT {
                        signal::notify(sig)
                    } else {
                        signal::default(sig)
                    }
                }
            };
            if let Err(e) = os_res {
                return Err(self.fatal(&format!("trap: signal {sig}: {e}"), 1));
            }
        }

        let res = match action {
            Some(act) => self.traps.set(sig, act),
            None => self.traps.clear(sig),
        };
        if let Err(msg) = res {
            return Err(self.fatal(&format!("trap: {msg}"), 1));
        }
        Ok(())
    }

    /// Check pending signals from `fe_ulib::signal::take` and run matching
    /// trap actions.
    pub fn run_pending_traps(&mut self) -> Exec<()> {
        while let Some(sig) = signal::take() {
            if self.running_traps.contains(&sig) {
                continue;
            }
            match self.traps.get(sig).cloned() {
                Some(TrapAction::Run(cmd)) => {
                    let saved_status = self.status;
                    let prev_trap_status = self.traps.set_active_exit_status(Some(saved_status));
                    self.running_traps.insert(sig);
                    let res = self.run_source(&cmd, None);
                    self.running_traps.remove(&sig);
                    self.traps.set_active_exit_status(prev_trap_status);
                    match res {
                        Ok(_) => {
                            self.status = saved_status;
                        }
                        Err(flow) => return Err(flow),
                    }
                }
                Some(TrapAction::Ignore) => {}
                None => {
                    if sig == SIGINT {
                        if self.interactive() {
                            self.status = 128 + SIGINT;
                            return Err(Flow::Interrupt);
                        }
                        return Err(Flow::Exit(128 + SIGINT));
                    }
                    if matches!(sig, SIGTERM | SIGHUP | SIGQUIT) && !self.interactive() {
                        return Err(Flow::Exit(128 + sig));
                    }
                }
            }
        }
        Ok(())
    }

    /// Run the `EXIT` trap before the shell terminates and return the final
    /// exit status per POSIX.
    ///
    /// An explicit `exit N` (or fatal abort) inside the `EXIT` trap overrides
    /// the shell exit code, while returning normally preserves the pre-trap
    /// exit status.
    pub fn run_exit_trap(&mut self) -> i32 {
        let saved = self.status;
        if self.running_traps.contains(&TRAP_EXIT) {
            return saved;
        }
        let Some(TrapAction::Run(cmd)) = self.traps.get(TRAP_EXIT).cloned() else {
            return saved;
        };
        let prev_trap_status = self.traps.set_active_exit_status(Some(saved));
        self.running_traps.insert(TRAP_EXIT);
        let result = self.run_source(&cmd, None);
        self.running_traps.remove(&TRAP_EXIT);
        self.traps.set_active_exit_status(prev_trap_status);
        let final_code = match result {
            Err(Flow::Exit(code)) | Err(Flow::Abort(code)) => code,
            Ok(_)
            | Err(Flow::Return(_))
            | Err(Flow::Break(_))
            | Err(Flow::Continue(_))
            | Err(Flow::Interrupt) => saved,
        };
        self.status = final_code;
        final_code
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_signal_names_and_numbers() {
        assert_eq!(Traps::parse_signal("EXIT"), Some(TRAP_EXIT));
        assert_eq!(Traps::parse_signal("exit"), Some(TRAP_EXIT));
        assert_eq!(Traps::parse_signal("0"), Some(TRAP_EXIT));
        assert_eq!(Traps::parse_signal("INT"), Some(SIGINT));
        assert_eq!(Traps::parse_signal("SIGINT"), Some(SIGINT));
        assert_eq!(Traps::parse_signal("sigterm"), Some(SIGTERM));
        assert_eq!(Traps::parse_signal("15"), Some(SIGTERM));
        assert_eq!(Traps::parse_signal("HUP"), Some(SIGHUP));
        assert_eq!(Traps::parse_signal("NOPE"), None);
        assert_eq!(Traps::parse_signal("999"), None);
        assert_eq!(Traps::signal_name(TRAP_EXIT), Some("EXIT"));
        assert_eq!(Traps::signal_name(SIGINT), Some("INT"));
        assert_eq!(Traps::signal_name(5), None);
    }

    #[test]
    fn set_and_clear_validate_signals() {
        let mut traps = Traps::default();
        assert!(traps.is_empty());
        traps
            .set(TRAP_EXIT, TrapAction::Run("true".into()))
            .unwrap();
        assert_eq!(traps.get(TRAP_EXIT), Some(&TrapAction::Run("true".into())));
        traps.set(SIGINT, TrapAction::Ignore).unwrap();
        assert_eq!(traps.ignored_signals(), vec![SIGINT]);
        assert!(traps.set(SIGKILL, TrapAction::Ignore).is_err());
        assert!(traps.set(SIGSTOP, TrapAction::Ignore).is_err());
        traps.clear(TRAP_EXIT).unwrap();
        assert_eq!(traps.get(TRAP_EXIT), None);
    }
}
